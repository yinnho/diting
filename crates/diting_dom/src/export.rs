//! Rendered-DOM HTML exporter for agent-facing HTML & Markdown pipelines.
//!
//! Unlike `DomTree::outer_html` (which must preserve exact DOM serialization
//! semantics for `Element.outerHTML`), `export_html` produces a flat-tree HTML
//! snapshot suitable for downstream Markdown conversion and media extraction:
//! - Flattens open/closed Shadow DOM roots and projects `<slot>` assignments
//!   (falling back to `<slot>` children when unassigned).
//! - Optionally inlines loaded `<iframe>` child documents inside a wrapper
//!   `<div data-diting-frame-url="...">` (HTML5 parses `<iframe>` contents as
//!   raw text, so a `<div>` wrapper lets downstream HTML parsers walk the
//!   inlined subtree as real elements while preserving the child base URL).
//! - Optionally drops hidden serialized JSON state blobs (`>= 512` bytes inside
//!   `hidden` or `style="display:none"` leaves) while keeping collapsed tabs,
//!   `<details>`, and `sr-only` structural headings intact.
//! - Enforces iterative worklist traversal, cycle caps, frame-depth caps, and
//!   output byte caps.

use crate::tree::{Attribute, DomTree, NodeData, NodeId};
use std::collections::HashSet;

pub const DEFAULT_MAX_FRAME_DEPTH: u8 = 4;
pub const DEFAULT_MAX_EXPORT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameInlineMode {
    /// Wrap inlined `<iframe>` subtrees in `<div data-diting-frame-url="...">`
    /// so Markdown converters walk child elements directly.
    Div,
    /// Serialize inlined `<iframe>` subtrees as valid HTML5
    /// `<iframe ... srcdoc="..." data-frame-url="..."></iframe>`, preserving
    /// frame dimensions, visibility attributes, and per-frame base URLs.
    Srcdoc,
}

#[derive(Debug, Clone)]
pub struct DomExportOptions {
    pub flatten_shadow: bool,
    pub with_frames: bool,
    pub frame_inline_mode: FrameInlineMode,
    pub drop_hidden_json_blobs: bool,
    pub max_frame_depth: u8,
    pub max_bytes: usize,
}

impl Default for DomExportOptions {
    fn default() -> Self {
        Self {
            flatten_shadow: true,
            with_frames: true,
            frame_inline_mode: FrameInlineMode::Div,
            drop_hidden_json_blobs: true,
            max_frame_depth: DEFAULT_MAX_FRAME_DEPTH,
            max_bytes: DEFAULT_MAX_EXPORT_BYTES,
        }
    }
}

impl DomExportOptions {
    /// Options for full HTML document export (`format: "html"`), using
    /// `FrameInlineMode::Srcdoc` so embedded `<iframe>` documents retain their
    /// own base URLs and host visibility attributes.
    pub fn html_document() -> Self {
        Self {
            frame_inline_mode: FrameInlineMode::Srcdoc,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone)]
pub struct EmbeddedDoc {
    pub doc_node: NodeId,
    pub base_url: String,
}

pub trait EmbeddedDocProvider {
    fn iframe_document(&self, iframe_node: NodeId) -> Option<EmbeddedDoc>;
}

#[derive(Debug, Clone)]
pub struct ExportResult {
    pub html: String,
    pub truncated: bool,
    pub inlined_frames: usize,
}

enum ExportWork {
    Node { id: NodeId, frame_depth: u8 },
    CloseTag(String),
    LeaveFrame(NodeId),
}

impl DomTree {
    pub fn export_html(
        &self,
        root: NodeId,
        opts: &DomExportOptions,
        frames: Option<&dyn EmbeddedDocProvider>,
    ) -> ExportResult {
        let mut buf = String::new();
        let mut truncated = false;
        let mut inlined_frames = 0usize;
        let mut visited_docs: HashSet<NodeId> = HashSet::new();
        visited_docs.insert(root);

        let mut stack = vec![ExportWork::Node {
            id: root,
            frame_depth: 0,
        }];
        let max_steps = self.node_slot_count().saturating_mul(4).saturating_add(64);
        let mut steps = 0usize;

        while let Some(work) = stack.pop() {
            if buf.len() >= opts.max_bytes {
                truncated = true;
                break;
            }
            steps += 1;
            if steps > max_steps {
                truncated = true;
                break;
            }

            let (node_id, frame_depth) = match work {
                ExportWork::CloseTag(tag) => {
                    if push_str_capped("</", &mut buf, opts.max_bytes)
                        || push_str_capped(&tag, &mut buf, opts.max_bytes)
                        || push_str_capped(">", &mut buf, opts.max_bytes)
                    {
                        truncated = true;
                        break;
                    }
                    continue;
                }
                ExportWork::LeaveFrame(doc_id) => {
                    visited_docs.remove(&doc_id);
                    continue;
                }
                ExportWork::Node { id, frame_depth } => (id, frame_depth),
            };

            let Some(node) = self.get_node(node_id) else {
                continue;
            };

            match &node.data {
                NodeData::Document | NodeData::DocumentFragment => {
                    for c in self.children(node_id).into_iter().rev() {
                        stack.push(ExportWork::Node { id: c, frame_depth });
                    }
                }
                NodeData::Doctype { name, .. } => {
                    if push_str_capped("<!DOCTYPE ", &mut buf, opts.max_bytes)
                        || push_str_capped(name, &mut buf, opts.max_bytes)
                        || push_str_capped(">", &mut buf, opts.max_bytes)
                    {
                        truncated = true;
                        break;
                    }
                }
                NodeData::Element {
                    name,
                    attrs,
                    template_contents,
                    ..
                } => {
                    let tag = name.local.as_str();
                    let html_ns = name.ns.as_str() == "http://www.w3.org/1999/xhtml";

                    if opts.drop_hidden_json_blobs && self.is_hidden_json_blob(node_id, attrs) {
                        continue;
                    }

                    // Flatten <slot> to its assigned nodes (or fallback children).
                    if opts.flatten_shadow && html_ns && tag == "slot" {
                        let projected = self
                            .assigned_nodes(node_id)
                            .filter(|v| !v.is_empty())
                            .unwrap_or_else(|| self.children(node_id));
                        for c in projected.into_iter().rev() {
                            stack.push(ExportWork::Node { id: c, frame_depth });
                        }
                        continue;
                    }

                    // Inline loaded <iframe>/<frame> child documents either as `<div data-diting-frame-url>`
                    // (Markdown mode) or `<iframe|frame ... srcdoc="..." data-frame-url="...">` (HTML mode).
                    if opts.with_frames
                        && html_ns
                        && (tag == "iframe" || tag == "frame")
                        && frame_depth < opts.max_frame_depth
                    {
                        if let Some(emb) = frames.and_then(|p| p.iframe_document(node_id)) {
                            if visited_docs.insert(emb.doc_node) {
                                inlined_frames += 1;
                                match opts.frame_inline_mode {
                                    FrameInlineMode::Div => {
                                        if push_str_capped(
                                            "<div data-diting-frame-url=\"",
                                            &mut buf,
                                            opts.max_bytes,
                                        ) || escape_attr_capped(
                                            &emb.base_url,
                                            &mut buf,
                                            opts.max_bytes,
                                        ) || push_str_capped("\">", &mut buf, opts.max_bytes)
                                        {
                                            visited_docs.remove(&emb.doc_node);
                                            truncated = true;
                                            break;
                                        }
                                        stack.push(ExportWork::LeaveFrame(emb.doc_node));
                                        stack.push(ExportWork::CloseTag("div".to_string()));
                                        for c in self.children(emb.doc_node).into_iter().rev() {
                                            stack.push(ExportWork::Node {
                                                id: c,
                                                frame_depth: frame_depth + 1,
                                            });
                                        }
                                        continue;
                                    }
                                    FrameInlineMode::Srcdoc => {
                                        let rem_bytes = opts.max_bytes.saturating_sub(buf.len());
                                        let mut child_opts = opts.clone();
                                        child_opts.max_bytes = rem_bytes;
                                        let child_res = self.export_subdocument(
                                            emb.doc_node,
                                            &child_opts,
                                            frames,
                                            frame_depth + 1,
                                            &mut visited_docs,
                                        );
                                        inlined_frames += child_res.inlined_frames;
                                        let mut hit_cap =
                                            push_str_capped("<", &mut buf, opts.max_bytes)
                                                || push_str_capped(tag, &mut buf, opts.max_bytes);
                                        if !hit_cap {
                                            for attr in attrs {
                                                let local = attr.name.local.as_str();
                                                if attr.name.prefix.is_none()
                                                    && (local.eq_ignore_ascii_case("srcdoc")
                                                        || local
                                                            .eq_ignore_ascii_case("data-frame-url"))
                                                {
                                                    continue;
                                                }
                                                if push_str_capped(" ", &mut buf, opts.max_bytes) {
                                                    hit_cap = true;
                                                    break;
                                                }
                                                if let Some(prefix) = &attr.name.prefix {
                                                    if !prefix.is_empty()
                                                        && (push_str_capped(
                                                            prefix,
                                                            &mut buf,
                                                            opts.max_bytes,
                                                        ) || push_str_capped(
                                                            ":",
                                                            &mut buf,
                                                            opts.max_bytes,
                                                        ))
                                                    {
                                                        hit_cap = true;
                                                        break;
                                                    }
                                                }
                                                if push_str_capped(local, &mut buf, opts.max_bytes)
                                                    || push_str_capped(
                                                        "=\"",
                                                        &mut buf,
                                                        opts.max_bytes,
                                                    )
                                                    || escape_attr_capped(
                                                        &attr.value,
                                                        &mut buf,
                                                        opts.max_bytes,
                                                    )
                                                    || push_str_capped(
                                                        "\"",
                                                        &mut buf,
                                                        opts.max_bytes,
                                                    )
                                                {
                                                    hit_cap = true;
                                                    break;
                                                }
                                            }
                                        }
                                        if !hit_cap {
                                            hit_cap = push_str_capped(
                                                " srcdoc=\"",
                                                &mut buf,
                                                opts.max_bytes,
                                            ) || escape_srcdoc_capped(
                                                &child_res.html,
                                                &mut buf,
                                                opts.max_bytes,
                                            ) || push_str_capped(
                                                "\" data-frame-url=\"",
                                                &mut buf,
                                                opts.max_bytes,
                                            ) || escape_attr_capped(
                                                &emb.base_url,
                                                &mut buf,
                                                opts.max_bytes,
                                            );
                                        }
                                        let mut fallback_truncated = false;
                                        if !hit_cap {
                                            if is_void_element(tag) {
                                                hit_cap = push_str_capped(
                                                    "\">",
                                                    &mut buf,
                                                    opts.max_bytes,
                                                );
                                            } else {
                                                hit_cap = push_str_capped(
                                                    "\">",
                                                    &mut buf,
                                                    opts.max_bytes,
                                                );
                                                if !hit_cap {
                                                    let fb_rem =
                                                        opts.max_bytes.saturating_sub(buf.len());
                                                    let mut fb_opts = opts.clone();
                                                    fb_opts.frame_inline_mode =
                                                        FrameInlineMode::Div;
                                                    fb_opts.max_bytes = fb_rem;
                                                    let fb_res = self.export_subdocument(
                                                        emb.doc_node,
                                                        &fb_opts,
                                                        frames,
                                                        frame_depth + 1,
                                                        &mut visited_docs,
                                                    );
                                                    fallback_truncated = fb_res.truncated;
                                                    hit_cap = push_iframe_fallback_capped(
                                                        &fb_res.html,
                                                        &mut buf,
                                                        opts.max_bytes,
                                                    ) || push_str_capped(
                                                        "</",
                                                        &mut buf,
                                                        opts.max_bytes,
                                                    ) || push_str_capped(
                                                        tag,
                                                        &mut buf,
                                                        opts.max_bytes,
                                                    ) || push_str_capped(
                                                        ">",
                                                        &mut buf,
                                                        opts.max_bytes,
                                                    );
                                                }
                                            }
                                        }
                                        visited_docs.remove(&emb.doc_node);
                                        if hit_cap
                                            || child_res.truncated
                                            || fallback_truncated
                                            || buf.len() >= opts.max_bytes
                                        {
                                            truncated = true;
                                            break;
                                        }
                                        continue;
                                    }
                                }
                            }
                        }
                    }

                    let mut hit_cap = push_str_capped("<", &mut buf, opts.max_bytes)
                        || push_str_capped(tag, &mut buf, opts.max_bytes);
                    if !hit_cap {
                        for attr in attrs {
                            if push_str_capped(" ", &mut buf, opts.max_bytes) {
                                hit_cap = true;
                                break;
                            }
                            if let Some(prefix) = &attr.name.prefix {
                                if !prefix.is_empty()
                                    && (push_str_capped(prefix, &mut buf, opts.max_bytes)
                                        || push_str_capped(":", &mut buf, opts.max_bytes))
                                {
                                    hit_cap = true;
                                    break;
                                }
                            }
                            if push_str_capped(attr.name.local.as_str(), &mut buf, opts.max_bytes)
                                || push_str_capped("=\"", &mut buf, opts.max_bytes)
                                || escape_attr_capped(&attr.value, &mut buf, opts.max_bytes)
                                || push_str_capped("\"", &mut buf, opts.max_bytes)
                            {
                                hit_cap = true;
                                break;
                            }
                        }
                    }
                    if !hit_cap {
                        hit_cap = push_str_capped(">", &mut buf, opts.max_bytes);
                    }
                    if hit_cap {
                        truncated = true;
                        break;
                    }

                    if !html_ns || !is_void_element(tag) {
                        stack.push(ExportWork::CloseTag(tag.to_string()));
                        let child_source = if opts.flatten_shadow {
                            if let Some(sr) = self.shadow_root(node_id) {
                                sr
                            } else {
                                template_contents.unwrap_or(node_id)
                            }
                        } else {
                            template_contents.unwrap_or(node_id)
                        };
                        for c in self.children(child_source).into_iter().rev() {
                            stack.push(ExportWork::Node { id: c, frame_depth });
                        }
                    }
                }
                NodeData::Text { contents } => {
                    let hit_cap =
                        if self.parent_is_raw_text(node.parent, self.is_scripting_enabled()) {
                            push_str_capped(contents, &mut buf, opts.max_bytes)
                        } else {
                            escape_text_capped(contents, &mut buf, opts.max_bytes)
                        };
                    if hit_cap {
                        truncated = true;
                        break;
                    }
                }
                NodeData::Comment { .. } | NodeData::ProcessingInstruction { .. } => {}
            }
        }

        ExportResult {
            html: buf,
            truncated,
            inlined_frames,
        }
    }

    fn export_subdocument(
        &self,
        root: NodeId,
        opts: &DomExportOptions,
        frames: Option<&dyn EmbeddedDocProvider>,
        initial_depth: u8,
        visited_docs: &mut HashSet<NodeId>,
    ) -> ExportResult {
        struct ExclusionProvider<'a> {
            inner: Option<&'a dyn EmbeddedDocProvider>,
            blocked: HashSet<NodeId>,
        }
        impl EmbeddedDocProvider for ExclusionProvider<'_> {
            fn iframe_document(&self, iframe_node: NodeId) -> Option<EmbeddedDoc> {
                self.inner
                    .and_then(|p| p.iframe_document(iframe_node))
                    .filter(|emb| !self.blocked.contains(&emb.doc_node))
            }
        }
        let mut sub_opts = opts.clone();
        sub_opts.max_frame_depth = opts.max_frame_depth.saturating_sub(initial_depth);
        let guard = ExclusionProvider {
            inner: frames,
            blocked: visited_docs.clone(),
        };
        self.export_html(root, &sub_opts, Some(&guard))
    }

    /// Mirrors moli-html2md's visibility rule: keep collapsed tabs, `<details>`,
    /// and `sr-only` structural headings, but drop hidden leaves that contain
    /// only a large (`>= 512` bytes) serialized JSON object/array state blob.
    fn is_hidden_json_blob(&self, node_id: NodeId, attrs: &[Attribute]) -> bool {
        let mut hidden = false;
        for attr in attrs {
            let local = attr.name.local.as_str();
            if local.eq_ignore_ascii_case("hidden") {
                hidden = true;
                break;
            }
            if local.eq_ignore_ascii_case("style") && inline_display_none(&attr.value) {
                hidden = true;
                break;
            }
        }
        if !hidden {
            return false;
        }
        let kids = self.children(node_id);
        if kids.len() != 1 {
            return false;
        }
        let Some(child) = self.get_node(kids[0]) else {
            return false;
        };
        let NodeData::Text { contents } = &child.data else {
            return false;
        };
        let trimmed = contents.trim();
        trimmed.len() >= 512
            && ((trimmed.starts_with('{') && trimmed.ends_with('}'))
                || (trimmed.starts_with('[') && trimmed.ends_with(']')))
    }
}

/// Parses inline `style` `display` declarations with CSS cascade + `!important`
/// precedence, returning `Some(true)` for `display: none`, `Some(false)` for an
/// explicit non-`none` `display`, and `None` when `display` is not declared.
pub fn inline_display_is_none(style: &str) -> Option<bool> {
    let mut display: Option<(bool, bool)> = None;
    for decl in style.split(';') {
        let Some((prop, val)) = decl.split_once(':') else {
            continue;
        };
        if !prop.trim().eq_ignore_ascii_case("display") {
            continue;
        }
        let lower = val.trim().to_ascii_lowercase();
        let important = lower.trim_end().ends_with("!important");
        let clean = lower.trim_end_matches("!important").trim();
        if clean.is_empty() {
            continue;
        }
        if !display.is_some_and(|(_, prev_imp)| prev_imp && !important) {
            display = Some((clean == "none", important));
        }
    }
    display.map(|(is_none, _)| is_none)
}

fn inline_display_none(style: &str) -> bool {
    inline_display_is_none(style) == Some(true)
}

use crate::serialize::is_void_element;

/// Append UTF-8 characters from `s` into `buf` without exceeding `max_bytes`.
/// Returns `true` if `s` was truncated (did not fit completely).
fn push_str_capped(s: &str, buf: &mut String, max_bytes: usize) -> bool {
    let rem = max_bytes.saturating_sub(buf.len());
    if s.len() <= rem {
        buf.push_str(s);
        return false;
    }
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > rem {
            break;
        }
        end = next;
    }
    buf.push_str(&s[..end]);
    true
}

fn escape_text_capped(s: &str, buf: &mut String, max_bytes: usize) -> bool {
    for c in s.chars() {
        let piece_len = match c {
            '&' => 5,
            '<' | '>' => 4,
            '\u{00A0}' => 6,
            _ => c.len_utf8(),
        };
        if buf.len().saturating_add(piece_len) > max_bytes {
            return true;
        }
        match c {
            '&' => buf.push_str("&amp;"),
            '<' => buf.push_str("&lt;"),
            '>' => buf.push_str("&gt;"),
            '\u{00A0}' => buf.push_str("&nbsp;"),
            _ => buf.push(c),
        }
    }
    false
}

fn escape_attr_capped(s: &str, buf: &mut String, max_bytes: usize) -> bool {
    for c in s.chars() {
        let piece_len = match c {
            '&' => 5,
            '"' | '\u{00A0}' => 6,
            _ => c.len_utf8(),
        };
        if buf.len().saturating_add(piece_len) > max_bytes {
            return true;
        }
        match c {
            '&' => buf.push_str("&amp;"),
            '"' => buf.push_str("&quot;"),
            '\u{00A0}' => buf.push_str("&nbsp;"),
            _ => buf.push(c),
        }
    }
    false
}

/// Attribute escaping for `iframe[srcdoc]` that also escapes `<` and `>` as
/// `&lt;` / `&gt;` so HTML tokenizers and attribute scanners never misread
/// embedded tags inside `srcdoc="..."`.
fn escape_srcdoc_capped(s: &str, buf: &mut String, max_bytes: usize) -> bool {
    for c in s.chars() {
        let piece_len = match c {
            '&' => 5,
            '<' | '>' => 4,
            '"' | '\u{00A0}' => 6,
            _ => c.len_utf8(),
        };
        if buf.len().saturating_add(piece_len) > max_bytes {
            return true;
        }
        match c {
            '&' => buf.push_str("&amp;"),
            '<' => buf.push_str("&lt;"),
            '>' => buf.push_str("&gt;"),
            '"' => buf.push_str("&quot;"),
            '\u{00A0}' => buf.push_str("&nbsp;"),
            _ => buf.push(c),
        }
    }
    false
}

/// Append fallback HTML inside `<iframe ...>...</iframe>`, neutralizing any
/// literal `</iframe` sequence (e.g. inside an inline `<script>`) so the outer
/// `</iframe>` element cannot be closed prematurely.
fn push_iframe_fallback_capped(s: &str, buf: &mut String, max_bytes: usize) -> bool {
    let bytes = s.as_bytes();
    let mut last = 0usize;
    let mut i = 0usize;
    while i + 8 <= bytes.len() {
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 8].eq_ignore_ascii_case(b"iframe")
        {
            if push_str_capped(&s[last..i], buf, max_bytes)
                || push_str_capped("&lt;/", buf, max_bytes)
            {
                return true;
            }
            last = i + 2;
            i += 8;
        } else {
            i += 1;
        }
    }
    push_str_capped(&s[last..], buf, max_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_html;
    use std::collections::HashMap;

    struct MapFrames(HashMap<NodeId, EmbeddedDoc>);
    impl EmbeddedDocProvider for MapFrames {
        fn iframe_document(&self, iframe_node: NodeId) -> Option<EmbeddedDoc> {
            self.0.get(&iframe_node).cloned()
        }
    }

    #[test]
    fn flattens_declarative_shadow_dom_and_projects_slots() {
        let tree = parse_html(
            r#"<!doctype html><html><body>
            <div id="host">
                <template shadowrootmode="open"><h2>Shadow Title</h2><slot>fallback</slot></template>
                <p>Slotted Body</p>
            </div>
            <div id="empty"><template shadowrootmode="open"><slot>default text</slot></template></div>
            </body></html>"#,
        );
        let res = tree.export_html(tree.document(), &DomExportOptions::default(), None);
        assert!(
            res.html.contains("<h2>Shadow Title</h2>"),
            "got: {}",
            res.html
        );
        assert!(
            res.html.contains("<p>Slotted Body</p>"),
            "got: {}",
            res.html
        );
        assert!(!res.html.contains("fallback"), "got: {}", res.html);
        assert!(res.html.contains("default text"), "got: {}", res.html);
    }

    #[test]
    fn drops_hidden_json_blobs_but_keeps_hidden_structural_headings() {
        let big_json = format!(r#"{{"payload":"{}"}}"#, "x".repeat(600));
        let html = format!(
            r#"<!doctype html><html><body>
            <div style="display:none">{big_json}</div>
            <h2 class="sr-only" hidden>GitHub features</h2>
            </body></html>"#
        );
        let tree = parse_html(&html);
        let res = tree.export_html(tree.document(), &DomExportOptions::default(), None);
        assert!(!res.html.contains("payload"), "json blob should be dropped");
        assert!(
            res.html.contains("GitHub features"),
            "structural heading must be preserved: {}",
            res.html
        );
    }

    #[test]
    fn inlines_iframe_subdocument_with_base_url_and_guards_cycles() {
        use diting_html5ever::{ns, LocalName, QualName};
        let tree =
            parse_html(r#"<!doctype html><html><body><iframe id="f"></iframe></body></html>"#);
        let iframe_id = tree.get_element_by_id("f").unwrap();
        let sub_doc = tree.new_node(NodeData::Document);
        let p = tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from("p")),
            attrs: vec![],
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        let t = tree.new_node(NodeData::Text {
            contents: "Inside Iframe".to_string(),
        });
        tree.append_child(p, t);
        tree.append_child(sub_doc, p);

        let mut map = HashMap::new();
        map.insert(
            iframe_id,
            EmbeddedDoc {
                doc_node: sub_doc,
                base_url: "https://example.com/frame/index.html".to_string(),
            },
        );
        let provider = MapFrames(map);
        let res = tree.export_html(
            tree.document(),
            &DomExportOptions::default(),
            Some(&provider),
        );
        assert_eq!(res.inlined_frames, 1);
        assert!(
            res.html
                .contains(r#"<div data-diting-frame-url="https://example.com/frame/index.html"><p>Inside Iframe</p></div>"#),
            "got: {}",
            res.html
        );

        let html_res = tree.export_html(
            tree.document(),
            &DomExportOptions::html_document(),
            Some(&provider),
        );
        assert_eq!(html_res.inlined_frames, 1);
        assert!(
            html_res
                .html
                .contains(r#"<iframe id="f" srcdoc="&lt;p&gt;Inside Iframe&lt;/p&gt;" data-frame-url="https://example.com/frame/index.html"><p>Inside Iframe</p></iframe>"#),
            "got: {}",
            html_res.html
        );
    }

    #[test]
    fn srcdoc_mode_flattens_nested_iframe_fallback_without_premature_close() {
        use diting_html5ever::{ns, LocalName, QualName};
        let tree =
            parse_html(r#"<!doctype html><html><body><iframe id="outer"></iframe></body></html>"#);
        let outer_if = tree.get_element_by_id("outer").unwrap();

        let level1_doc = tree.new_node(NodeData::Document);
        let inner_if = tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from("iframe")),
            attrs: vec![],
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        tree.append_child(level1_doc, inner_if);

        let level2_doc = tree.new_node(NodeData::Document);
        let p = tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from("p")),
            attrs: vec![],
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        let t = tree.new_node(NodeData::Text {
            contents: "Deep Leaf".to_string(),
        });
        tree.append_child(p, t);
        tree.append_child(level2_doc, p);

        let mut map = HashMap::new();
        map.insert(
            outer_if,
            EmbeddedDoc {
                doc_node: level1_doc,
                base_url: "https://example.com/l1.html".to_string(),
            },
        );
        map.insert(
            inner_if,
            EmbeddedDoc {
                doc_node: level2_doc,
                base_url: "https://example.com/dir/l2.html".to_string(),
            },
        );
        let provider = MapFrames(map);
        let res = tree.export_html(
            tree.document(),
            &DomExportOptions::html_document(),
            Some(&provider),
        );
        assert_eq!(
            res.html.matches("</iframe>").count(),
            1,
            "got: {}",
            res.html
        );
        assert!(
            res.html.contains(r#"data-frame-url="https://example.com/l1.html""#)
                && res.html.contains(r#"<div data-diting-frame-url="https://example.com/dir/l2.html"><p>Deep Leaf</p></div></iframe>"#),
            "nested fallback must flatten inner iframe as div: {}",
            res.html
        );
    }

    #[test]
    fn respects_max_bytes_truncation() {
        let big = format!("<p>{}</p>", "a".repeat(2000));
        let tree = parse_html(&big);
        let opts = DomExportOptions {
            max_bytes: 128,
            ..DomExportOptions::default()
        };
        let res = tree.export_html(tree.document(), &opts, None);
        assert!(res.truncated);
        assert!(
            res.html.len() <= opts.max_bytes,
            "exported {} bytes > max {}",
            res.html.len(),
            opts.max_bytes
        );
    }

    #[test]
    fn round59_export_enforces_max_bytes_inside_text_attrs_and_srcdoc() {
        use diting_html5ever::{ns, LocalName, QualName};
        // 1. Oversized text node with multi-byte UTF-8 and HTML-escaped chars
        //    must never exceed max_bytes.
        let big_text = format!(
            "<p title=\"{}\">{}</p>",
            "\"".repeat(500),
            "中&<".repeat(500)
        );
        let tree = parse_html(&big_text);
        let opts = DomExportOptions {
            max_bytes: 96,
            ..DomExportOptions::default()
        };
        let res = tree.export_html(tree.document(), &opts, None);
        assert!(res.truncated);
        assert!(res.html.len() <= 96, "len={}", res.html.len());

        // 2. FrameInlineMode::Srcdoc escaping `"` -> `&quot;` (6x amplification)
        //    must stay strictly within max_bytes.
        let tree =
            parse_html(r#"<!doctype html><html><body><iframe id="f"></iframe></body></html>"#);
        let iframe_id = tree.get_element_by_id("f").unwrap();
        let sub_doc = tree.new_node(NodeData::Document);
        let p = tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from("p")),
            attrs: vec![],
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        let t = tree.new_node(NodeData::Text {
            contents: "\"".repeat(400),
        });
        tree.append_child(p, t);
        tree.append_child(sub_doc, p);
        let mut map = HashMap::new();
        map.insert(
            iframe_id,
            EmbeddedDoc {
                doc_node: sub_doc,
                base_url: "https://example.test/frame".to_string(),
            },
        );
        let provider = MapFrames(map);
        let srcdoc_opts = DomExportOptions {
            max_bytes: 160,
            ..DomExportOptions::html_document()
        };
        let res = tree.export_html(tree.document(), &srcdoc_opts, Some(&provider));
        assert!(res.truncated);
        assert!(
            res.html.len() <= srcdoc_opts.max_bytes,
            "srcdoc export blew cap: {} > {}",
            res.html.len(),
            srcdoc_opts.max_bytes
        );
    }
}
