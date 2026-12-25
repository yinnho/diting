//! Zero-serialization live-DOM -> Markdown conversion on `Page` via
//! `diting_html2md`.

use std::collections::HashSet;

use diting_html2md::{Converter, Options, Pruned};
use url::Url;

use super::Page;
use super::markdown_live_dom::LiveDom;

/// Options controlling live-DOM -> Markdown conversion via
/// [`Page::export_rendered_markdown_with_options`].
#[derive(Debug, Clone)]
pub struct RenderedMarkdownOptions<'a> {
    pub selector: Option<&'a str>,
    pub only_main_content: bool,
    pub exclude_selectors: &'a [String],
    pub reference_links: bool,
}

impl Default for RenderedMarkdownOptions<'_> {
    fn default() -> Self {
        Self {
            selector: None,
            only_main_content: true,
            exclude_selectors: &[],
            reference_links: false,
        }
    }
}

impl Page {
    /// Convert the live rendered DOM directly to Markdown, supporting Shadow
    /// DOM + `<slot>` projection, loaded `<iframe>` subdocuments with their own
    /// base URLs, live form control values, and optional CSS selector scoping.
    pub fn export_rendered_markdown(&mut self, selector: Option<&str>) -> String {
        self.export_rendered_markdown_with_options(&RenderedMarkdownOptions {
            selector,
            ..RenderedMarkdownOptions::default()
        })
    }

    /// Convert the live rendered DOM directly to Markdown with full support for
    /// `only_main_content`, `exclude_selectors`, and `reference_links` — without
    /// degrading to static `outerHTML` serialization + re-parse.
    pub fn export_rendered_markdown_with_options(
        &mut self,
        opts: &RenderedMarkdownOptions<'_>,
    ) -> String {
        let selector = opts.selector;
        if selector.map(str::trim).is_none_or(str::is_empty)
            && opts.exclude_selectors.is_empty()
            && self.content_type().eq_ignore_ascii_case("text/plain")
            && let Some(plain) = self
                .with_dom(|dom| {
                    let body = dom.query_selector("body").ok().flatten()?;
                    let children = dom.children(body);
                    if children.len() == 1
                        && dom
                            .with_node(children[0], |n| {
                                n.as_element()
                                    .is_some_and(|el| el.local.as_str().eq_ignore_ascii_case("pre"))
                            })
                            .unwrap_or(false)
                    {
                        Some(dom.text_content(children[0]))
                    } else {
                        None
                    }
                })
                .flatten()
        {
            return plain;
        }
        let (base_url_str, frame_map) = self.collect_frame_map_and_base(true);
        let frame_roots: Vec<(diting_dom::NodeId, String)> = frame_map
            .values()
            .map(|f| (f.doc_node, f.base_url.clone()))
            .collect();
        let styles = self
            .js
            .as_ref()
            .and_then(|js| js.export_markdown_styles_with_frames(&frame_roots));
        self.with_dom(|dom| {
            let trimmed_sel = selector.map(str::trim).filter(|s| !s.is_empty());
            let doc_el = dom.query_selector("html").ok().flatten();
            let body_el = dom.query_selector("body").ok().flatten();
            let mut excluded: HashSet<diting_dom::NodeId> = HashSet::new();
            for raw_sel in opts.exclude_selectors {
                let trimmed = raw_sel.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(ids) = dom.query_selector_all(trimmed) {
                    excluded.extend(ids);
                }
            }
            let view = dom.read_view();
            let base_url = Url::parse(&base_url_str).ok();
            let roots = if let Some(sel) = trimmed_sel {
                match dom.query_selector_all(sel) {
                    Ok(matched) if !matched.is_empty() => matched,
                    _ => return String::new(),
                }
            } else {
                vec![body_el.unwrap_or_else(|| view.document())]
            };
            let live = LiveDom::new(&view, &frame_map, base_url.as_ref(), &roots)
                .with_computed_styles(styles.is_some());

            let md_opts = Options {
                default_code_language: Some("text".to_owned()),
                emit_anchors: true,
                hoist_fences: true,
                reference_links: opts.reference_links,
                ..Options::default()
            };
            let use_main = opts.only_main_content && trimmed_sel.is_none();
            fn convert_roots<D: diting_html2md::Dom<NodeId = diting_dom::NodeId>>(
                dom_ref: &D,
                roots: &[diting_dom::NodeId],
                md_opts: &Options,
                use_main: bool,
                parts: &mut Vec<String>,
            ) {
                for &root in roots {
                    let converter = Converter::new(md_opts.clone());
                    let md = if use_main {
                        diting_html2md::convert_main_content(&converter, dom_ref, root)
                    } else {
                        converter.convert(dom_ref, root)
                    };
                    if !md.is_empty() {
                        parts.push(md);
                    }
                }
            }
            let mut parts = Vec::new();
            if let Some(style_map) = styles.as_ref() {
                let md_dom = super::markdown_visibility::MarkdownDom::new(
                    &live, style_map, &roots, doc_el, body_el,
                );
                if excluded.is_empty() {
                    convert_roots(&md_dom, &roots, &md_opts, use_main, &mut parts);
                } else {
                    let pruned = Pruned::new(&md_dom, excluded);
                    convert_roots(&pruned, &roots, &md_opts, use_main, &mut parts);
                }
            } else if excluded.is_empty() {
                convert_roots(&live, &roots, &md_opts, use_main, &mut parts);
            } else {
                let pruned = Pruned::new(&live, excluded);
                convert_roots(&pruned, &roots, &md_opts, use_main, &mut parts);
            }
            parts.join("\n\n")
        })
        .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use diting_dom::{EmbeddedDoc, NodeData, ShadowRootMode, parse_html};

    use super::*;
    use crate::context::BrowserContext;

    #[test]
    fn live_dom_projects_shadow_slots_frames_and_live_controls() {
        let dom = parse_html(
            r#"<html><body>
                <my-card><p slot="title"><a href="/guide">Guide</a></p></my-card>
                <div id="slot-src"><slot name="title">Fallback Title</slot></div>
                <iframe src="https://sub.invalid/app/"></iframe>
                <input type="text" value="stale">
                <input type="checkbox">
            </body></html>"#,
        );
        let doc = dom.document();
        let host = dom.query_selector("my-card").unwrap().unwrap();
        let shadow = dom.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let slot_src = dom.query_selector("#slot-src").unwrap().unwrap();
        let slot_el = dom.query_selector("slot").unwrap().unwrap();
        dom.append_child(shadow, slot_el);
        dom.remove(slot_src);

        let iframe = dom.query_selector("iframe").unwrap().unwrap();
        let child_dom = parse_html(r#"<img src="pic.png" alt="SubPic">"#);
        let child_img = child_dom.query_selector("img").unwrap().unwrap();
        let child_doc_in_main = dom.new_node(NodeData::Document);
        if let Some(img_node) = child_dom.get_node(child_img) {
            let cloned_img = dom.new_node(img_node.data.clone());
            dom.append_child(child_doc_in_main, cloned_img);
        }
        let mut frame_map = HashMap::new();
        frame_map.insert(
            iframe,
            EmbeddedDoc {
                doc_node: child_doc_in_main,
                base_url: "https://sub.invalid/app/".to_string(),
            },
        );

        let text_input = dom.query_selector("input[type=text]").unwrap().unwrap();
        dom.with_node_mut(text_input, |n| n.set_live_value("fresh value".to_string()));
        let checkbox = dom.query_selector("input[type=checkbox]").unwrap().unwrap();
        dom.with_node_mut(checkbox, |n| n.set_live_checked(true));

        let view = dom.read_view();
        let base = Url::parse("https://root.invalid/index.html").unwrap();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, Some(&base), &roots);
        let md = Converter::new(Options::default()).convert(&live, doc);

        assert!(md.contains("[Guide](https://root.invalid/guide)"), "{md}");
        assert!(!md.contains("Fallback Title"), "{md}");
        assert!(
            md.contains("![SubPic](https://sub.invalid/app/pic.png)"),
            "{md}"
        );
        assert!(md.contains("fresh value"), "{md}");
        assert!(!md.contains("stale"), "{md}");
        assert!(md.contains("☑"), "{md}");
    }

    #[test]
    fn page_export_rendered_markdown_scopes_by_selector() {
        let ctx = Arc::new(BrowserContext::with_storage_and_network(
            "md-test".into(),
            None,
            false,
            None,
            None,
            true,
            None,
        ));
        let mut page = Page::new("md-test-page".into(), ctx);
        page.dom = Some(parse_html(
            r#"<html><body><nav>Nav Chrome</nav><main id="content"><h1>Article Title</h1></main></body></html>"#,
        ));
        page.url = Some(Url::parse("https://root.invalid/post").unwrap());

        let md = page.export_rendered_markdown(Some("#content"));
        assert!(md.contains("# Article Title"), "got: {md}");
        assert!(!md.contains("Nav Chrome"), "got: {md}");
    }

    #[test]
    fn wave_c4_live_dom_markdown_options_honor_exclude_and_full_mode_with_shadow_dom() {
        let ctx = Arc::new(BrowserContext::with_storage_and_network(
            "md-opts-test".into(),
            None,
            false,
            None,
            None,
            true,
            None,
        ));
        let mut page = Page::new("md-opts-page".into(), ctx);
        let dom = parse_html(
            r#"<html><body>
                <nav>Site Navigation Chrome</nav>
                <main>
                    <h1>Real Heading</h1>
                    <div class="ad-banner">Buy Widgets Now</div>
                    <x-card></x-card>
                    <p id="shadow-src">Shadow Payload Text</p>
                    <p>Body paragraph with substantial enough text to pass the main content pruning heuristic threshold comfortably even when navigation chrome is stripped away completely from the output markdown string.</p>
                </main>
            </body></html>"#,
        );
        let host = dom.query_selector("x-card").unwrap().unwrap();
        let shadow = dom.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let shadow_p = dom.query_selector("#shadow-src").unwrap().unwrap();
        dom.append_child(shadow, shadow_p);
        page.dom = Some(dom);
        page.url = Some(Url::parse("https://root.invalid/post").unwrap());

        let excl = vec![".ad-banner".to_string()];
        // Main-content mode with exclude_selectors: prunes nav AND .ad-banner, keeps Shadow DOM!
        let main_md = page.export_rendered_markdown_with_options(&RenderedMarkdownOptions {
            selector: None,
            only_main_content: true,
            exclude_selectors: &excl,
            reference_links: false,
        });
        assert!(main_md.contains("Real Heading"), "{main_md}");
        assert!(main_md.contains("Shadow Payload Text"), "{main_md}");
        assert!(!main_md.contains("Buy Widgets Now"), "{main_md}");
        assert!(!main_md.contains("Site Navigation Chrome"), "{main_md}");

        // Full mode (only_main_content: false) with exclude_selectors: keeps nav AND Shadow DOM, prunes .ad-banner!
        let full_md = page.export_rendered_markdown_with_options(&RenderedMarkdownOptions {
            selector: None,
            only_main_content: false,
            exclude_selectors: &excl,
            reference_links: false,
        });
        assert!(full_md.contains("Site Navigation Chrome"), "{full_md}");
        assert!(full_md.contains("Shadow Payload Text"), "{full_md}");
        assert!(!full_md.contains("Buy Widgets Now"), "{full_md}");
    }

    #[test]
    fn markdown_dom_applies_computed_visibility_disclosures_and_layout_boundaries() {
        use super::super::markdown_visibility::MarkdownDom;
        use diting_js::MarkdownStyle;

        let dom = parse_html(
            r#"<html><body>
                <div id="hidden-box">Secret</div>
                <div id="vis-parent">Veiled<span id="vis-child">Shown</span></div>
                <div id="cv-box">Skipped CV</div>
                <button aria-expanded="false" aria-controls="panel1">Tab</button>
                <div id="panel-wrap"><section id="panel1">Tab Content</section></div>
                <div id="flex-col"><span>Row1</span><span>Row2</span></div>
                <p>H<span id="sub">2</span>O and x<span id="sup">2</span></p>
            </body></html>"#,
        );
        let doc = dom.document();
        let doc_el = dom.query_selector("html").unwrap().unwrap();
        let body_el = dom.query_selector("body").unwrap().unwrap();
        let mut styles = HashMap::new();

        let hidden_box = dom.query_selector("#hidden-box").unwrap().unwrap();
        styles.insert(
            hidden_box,
            MarkdownStyle {
                display_none: true,
                ..Default::default()
            },
        );
        let vis_parent = dom.query_selector("#vis-parent").unwrap().unwrap();
        styles.insert(
            vis_parent,
            MarkdownStyle {
                visibility_hidden: true,
                own_visibility: true,
                ..Default::default()
            },
        );
        let vis_child = dom.query_selector("#vis-child").unwrap().unwrap();
        styles.insert(
            vis_child,
            MarkdownStyle {
                own_visibility: true,
                ..Default::default()
            },
        );
        let cv_box = dom.query_selector("#cv-box").unwrap().unwrap();
        styles.insert(
            cv_box,
            MarkdownStyle {
                hides_contents: true,
                ..Default::default()
            },
        );
        let panel_wrap = dom.query_selector("#panel-wrap").unwrap().unwrap();
        styles.insert(
            panel_wrap,
            MarkdownStyle {
                display_none: true,
                ..Default::default()
            },
        );
        let flex_col = dom.query_selector("#flex-col").unwrap().unwrap();
        styles.insert(
            flex_col,
            MarkdownStyle {
                display_flex_col: true,
                ..Default::default()
            },
        );
        for span_id in ["#flex-col span", "#sub", "#sup"] {
            for nid in dom.query_selector_all(span_id).unwrap() {
                let mut st = MarkdownStyle {
                    display_inline: true,
                    ..Default::default()
                };
                if span_id == "#sub" {
                    st.is_sub = true;
                } else if span_id == "#sup" {
                    st.is_sup = true;
                }
                styles.insert(nid, st);
            }
        }

        let view = dom.read_view();
        let frame_map = HashMap::new();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, None, &roots);
        let md_dom = MarkdownDom::new(&live, &styles, &roots, Some(doc_el), Some(body_el));
        let md = Converter::new(Options::default()).convert(&md_dom, doc);

        assert!(!md.contains("Secret"), "display:none suppressed: {md}");
        assert!(!md.contains("Veiled"), "visibility:hidden veiled: {md}");
        assert!(md.contains("Shown"), "visibility:visible restored: {md}");
        assert!(
            !md.contains("Skipped CV"),
            "content-visibility:hidden: {md}"
        );
        assert!(md.contains("Tab Content"), "disclosure preserved: {md}");
        assert!(
            md.contains("Row1\n\nRow2") || md.contains("Row1\nRow2"),
            "flex-col item block boundary: {md}"
        );
        assert!(md.contains("<sub>2</sub>"), "sub preserved: {md}");
        assert!(md.contains("<sup>2</sup>"), "sup preserved: {md}");
    }

    #[test]
    fn table_with_hidden_list_in_cell_renders_as_markdown_pipe_table() {
        let html = r#"<!doctype html><html><body>
            <table>
                <thead><tr><th>Rank</th><th>Song</th><th>Artist</th></tr></thead>
                <tbody>
                    <tr>
                        <td>1</td>
                        <td>First Song</td>
                        <td>
                            <a href="https://example.com/a">Artist A</a>
                            <div style="display:none;"><ul><li>Hidden Popup</li></ul></div>
                            <template><ul><li>Template Popup</li></ul></template>
                        </td>
                    </tr>
                </tbody>
            </table>
        </body></html>"#;
        let dom = parse_html(html);
        let view = dom.read_view();
        let doc = view.document();
        let frame_map = HashMap::new();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, None, &roots);
        let md = Converter::new(Options::default()).convert(&live, doc);
        assert!(
            !md.contains("<table>") && !md.contains("<td>"),
            "hidden <ul> inside <td> must not force raw HTML table fallback: {md}"
        );
        assert!(
            md.contains("| Rank | Song | Artist |"),
            "expected GFM pipe table header: {md}"
        );
        assert!(
            md.contains("| 1 | First Song | [Artist A](https://example.com/a) |"),
            "expected GFM pipe table row: {md}"
        );
    }

    #[test]
    fn presentational_tables_flatten_while_spanned_tables_preserve_html_structure() {
        let html = r#"<!doctype html><html><body>
            <table role="presentation">
                <tbody><tr><td>Layout A</td><td>Layout B</td></tr></tbody>
            </table>
            <table>
                <thead><tr><th colspan="2">Group</th></tr></thead>
                <tbody><tr><td>A</td><td>B</td></tr></tbody>
            </table>
            <table>
                <thead><tr><th>Key</th><th>Val</th></tr></thead>
                <tbody><tr><td rowspan="0">All</td><td>Row</td></tr></tbody>
            </table>
        </body></html>"#;
        let dom = parse_html(html);
        let view = dom.read_view();
        let doc = view.document();
        let frame_map = HashMap::new();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, None, &roots);
        let md = Converter::new(Options::default()).convert(&live, doc);
        assert!(
            !md.contains("| Layout A | Layout B |") && md.contains("Layout A\n\nLayout B"),
            "presentational table must expand into blocks: {md}"
        );
        assert!(
            md.contains("| Group |  |\n| --- | --- |\n| A | B |"),
            "bounded colspan table must expand into a 2D GFM pipe table: {md}"
        );
        assert!(
            md.contains("<table>") && md.contains("rowspan=\"0\""),
            "unbounded rowspan=0 table must preserve structure via HTML fallback: {md}"
        );
    }

    #[test]
    fn commonmark_escaping_protects_block_and_inline_triggers() {
        let html = r#"<!doctype html><html><body>
            <p># Real hash heading text</p>
            <p>1. Ordered lookalike</p>
            <p>quote `tick` text</p>
            <table>
                <thead><tr><th>Version</th><th>Cmd</th></tr></thead>
                <tbody><tr><td>v2.22.0</td><td><code>a|b</code></td></tr></tbody>
            </table>
        </body></html>"#;
        let dom = parse_html(html);
        let view = dom.read_view();
        let doc = view.document();
        let frame_map = HashMap::new();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, None, &roots);
        let md = Converter::new(Options::default()).convert(&live, doc);
        assert!(
            md.contains("\\# Real hash heading text"),
            "must escape ATX heading lookalike: {md}"
        );
        assert!(
            md.contains("1\\. Ordered lookalike"),
            "must escape ordered list lookalike: {md}"
        );
        assert!(
            md.contains("&#96;tick&#96;"),
            "must entity-escape literal backticks: {md}"
        );
        assert!(
            md.contains("| v2.22.0 | `a\\|b` |"),
            "table cells must escape pipe inside code spans: {md}"
        );
    }

    #[test]
    fn aria_hidden_subtree_accessible_buttons_and_heading_anchors() {
        let html = r##"<!doctype html><html><body>
            <a href="#basic">Jump to Basic</a>
            <h3 id="basic">Basic</h3>
            <div>
                <button aria-label="Save"><svg aria-hidden="true"></svg></button>
                <button aria-hidden="true" aria-label="Hidden Action"></button>
                <button>Visible Button</button>
                <a href="/save" aria-label="Save Link"><svg aria-hidden="true"></svg></a>
            </div>
            <table>
                <thead>
                    <tr>
                        <th>
                            <span>Name</span>
                            <span aria-hidden="true">
                                <span role="img" aria-label="caret-up"><svg aria-hidden="true"></svg></span>
                            </span>
                        </th>
                    </tr>
                </thead>
                <tbody>
                    <tr aria-hidden="true"><td></td></tr>
                    <tr><td>Alice</td></tr>
                </tbody>
            </table>
        </body></html>"##;
        let dom = parse_html(html);
        let view = dom.read_view();
        let doc = view.document();
        let frame_map = HashMap::new();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, None, &roots);
        let md = Converter::new(Options::default()).convert(&live, doc);
        assert!(
            md.contains("<span id=\"basic\"></span>\n\n### Basic"),
            "referenced heading target must emit before ATX heading: {md}"
        );
        assert!(
            !md.contains("Save\n")
                && !md.contains("Hidden Action")
                && md.contains("[Save Link](/save)"),
            "icon-only button aria-label is omitted while accessible link preserves aria-label: {md}"
        );
        assert!(
            md.contains("Visible Button"),
            "visible button text must be preserved: {md}"
        );
        assert!(
            !md.contains("caret-up"),
            "aria-hidden subtree must not synthesize accessible fallback labels: {md}"
        );
        assert!(
            md.contains("| Name |\n| --- |\n| Alice |"),
            "empty aria-hidden measure row must be omitted: {md}"
        );
    }

    #[test]
    fn css_clip_path_measure_row_and_inline_block_spacing() {
        use super::super::markdown_visibility::MarkdownDom;
        use diting_js::MarkdownStyle;

        let dom = parse_html(
            r#"<!doctype html><html><body>
                <a href="https://login.example/"><i id="ico">NAVER</i>Login</a>
                <table>
                    <thead><tr><th>Col<span id="sr1" aria-hidden="true">↦</span></th></tr></thead>
                    <tbody>
                        <tr aria-hidden="true"><td><div id="meas">Duplicate Header</div></td></tr>
                        <tr><td>Val<span id="sr2">(external)</span></td></tr>
                    </tbody>
                </table>
            </body></html>"#,
        );
        let doc = dom.document();
        let doc_el = dom.query_selector("html").unwrap().unwrap();
        let body_el = dom.query_selector("body").unwrap().unwrap();
        let mut styles = HashMap::new();

        styles.insert(
            dom.query_selector("#ico").unwrap().unwrap(),
            MarkdownStyle {
                display_inline_block: true,
                inline_block_has_box_spacing: true,
                ..MarkdownStyle::default()
            },
        );
        styles.insert(
            dom.query_selector("#sr1").unwrap().unwrap(),
            MarkdownStyle {
                display_inline: true,
                out_of_flow_positioned: true,
                visually_clipped: true,
                ..MarkdownStyle::default()
            },
        );
        styles.insert(
            dom.query_selector("#meas").unwrap().unwrap(),
            MarkdownStyle {
                visually_clipped: true,
                ..MarkdownStyle::default()
            },
        );
        styles.insert(
            dom.query_selector("#sr2").unwrap().unwrap(),
            MarkdownStyle {
                display_inline: true,
                out_of_flow_positioned: true,
                visually_clipped: true,
                ..MarkdownStyle::default()
            },
        );

        let view = dom.read_view();
        let frame_map = HashMap::new();
        let roots = vec![doc];
        let live = LiveDom::new(&view, &frame_map, None, &roots);
        let md_dom = MarkdownDom::new(&live, &styles, &roots, Some(doc_el), Some(body_el));
        let md = Converter::new(Options::default()).convert(&md_dom, doc);
        assert!(
            md.contains("[*NAVER* Login](https://login.example/)"),
            "inline-block with box spacing must separate adjacent text: {md}"
        );
        assert!(
            !md.contains("↦") && !md.contains("(external)") && !md.contains("Duplicate Header"),
            "clip-path:inset(50%) and zero-height aria-hidden measure rows must be suppressed: {md}"
        );
        assert!(
            md.contains("| Col |\n| --- |\n| Val |"),
            "table must stay clean after suppressing hidden markers and measure row: {md}"
        );
    }

    #[tokio::test]
    async fn closed_popover_is_hidden_and_show_popover_reveals_it() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><body>\
            <div id='menu' popover='auto'><a href='/p'>Closed Menu Item</a></div>\
            <div id='openpop' popover='manual'>Open Popover Text</div>\
            <main><h1>Visible Heading</h1></main>\
            <script>document.getElementById('openpop').showPopover();</script>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let md = page.export_rendered_markdown(None);
        assert!(
            !md.contains("Closed Menu Item"),
            "closed [popover] must be hidden by UA display:none: {md}"
        );
        assert!(
            md.contains("Open Popover Text") && md.contains("Visible Heading"),
            "showPopover() must match :popover-open and remain visible: {md}"
        );
    }

    #[tokio::test]
    async fn text_plain_document_exports_unwrapped_markdown_body() {
        let mut page = crate::page::tests::test_page();
        page.navigate("data:text/plain,RFC%209110%0A%0A1.%20Introduction%0APlain%20text%20body.")
            .await
            .unwrap();
        assert_eq!(page.content_type(), "text/plain");
        let md = page.export_rendered_markdown(None);
        assert_eq!(
            md, "RFC 9110\n\n1. Introduction\nPlain text body.",
            "text/plain document must not be wrapped in code fences: {md}"
        );
    }

    #[tokio::test]
    async fn closed_details_and_nav_dropdown_visibility() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><head><style>\
            details:not([open]) > *:not(summary) { display: none !important; }\
            .dropdown-menu { display: none; }\
            .spaced { margin-left: 5px; }\
            </style></head><body>\
            <header>\
                <details><summary>Products</summary><div><a href='/nav-sub'>Header Menu Item</a></div></details>\
            </header>\
            <nav>\
                <div class='dropdown-menu'>\
                    <ul><li><a href='/special'>Collapsed Nav Dropdown</a></li></ul>\
                </div>\
                <div style='display:none'>Inline Hidden Nav</div>\
            </nav>\
            <main>\
                <p><small>$</small><b class='spaced'>10</b><span>.90</span></p>\
                <details><summary>Expand README</summary><p>Closed details prose</p><div hidden>Secret Hidden Block</div></details>\
                <details><summary aria-haspopup='menu'>Code</summary><div>Clone HTTPS Popup</div></details>\
                <div hidden style='display:block'>Revealed Hidden Attr</div>\
                <p><span style='content-visibility:hidden'>Inline CV Text</span></p>\
            </main>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let md = page.export_rendered_markdown(None);
        assert!(
            md.contains("\\$**10**.90") || md.contains("$**10**.90"),
            "inline element with margin must not split compound price scalar: {md}"
        );
        assert!(
            md.contains("Closed details prose"),
            "closed <details> children in content context must remain in Markdown: {md}"
        );
        assert!(
            md.contains("Revealed Hidden Attr"),
            "author display:block must override [hidden] presentational hint: {md}"
        );
        assert!(
            md.contains("Inline CV Text"),
            "content-visibility:hidden does not apply to inline flow boxes: {md}"
        );
        assert!(
            !md.contains("Header Menu Item")
                && !md.contains("Collapsed Nav Dropdown")
                && !md.contains("Clone HTTPS Popup")
                && !md.contains("Inline Hidden Nav")
                && !md.contains("Secret Hidden Block"),
            "navigation dropdowns, popup menus, inline display:none, and [hidden] must stay suppressed: {md}"
        );
    }

    #[tokio::test]
    async fn shadow_slot_siblings_root_veil_revert_and_aria_hidden_svg_use() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html style='visibility:hidden'><head><style>\
            .reverted { visibility: hidden; }\
            .reverted { visibility: revert; }\
            @layer base { .layered { visibility: hidden; } .layered { visibility: revert-layer; } }\
            </style></head><body>\
            <svg aria-hidden='true' viewBox='0 0 20 20'><path id='q' d='M0 0'/><use href='#q'/></svg>\
            <div id='host'><span slot='b'>Second</span><span>Unslotted</span><span slot='a'>First</span><span slot='a'>Uno</span></div>\
            <p class='reverted'>Origin revert text</p>\
            <p class='layered'>Layer revert text</p>\
            <p style='visibility:var(--missing)'>IACVT veil text</p>\
            <p style='visibility:hidden'>Explicitly hidden duplicate</p>\
            <script>\
                const h = document.getElementById('host');\
                const sr = h.attachShadow({ mode: 'open' });\
                sr.innerHTML = '<slot name=\"a\">Fallback</slot> | <slot name=\"b\"></slot>';\
            </script>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let md = page.export_rendered_markdown(None);
        assert!(
            !md.contains("<span id=\"q\">"),
            "aria-hidden SVG <use href='#q'> must not emit HTML fragment anchor: {md}"
        );
        assert!(
            md.contains("First") && md.contains("Uno") && md.contains("Second"),
            "multiple slotted siblings must traverse via flat-tree next_sibling: {md}"
        );
        assert!(
            !md.contains("Unslotted") && !md.contains("Fallback"),
            "unslotted light DOM and replaced slot fallback must not leak: {md}"
        );
        assert!(
            md.contains("Origin revert text")
                && md.contains("Layer revert text")
                && md.contains("IACVT veil text")
                && !md.contains("Explicitly hidden duplicate"),
            "visibility revert/revert-layer/IACVT must inherit root veil cleanly: {md}"
        );
    }

    #[tokio::test]
    async fn custom_elements_defined_inline_flex_margins_and_opacity_zero_aria_hidden() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><head><style>\
            x-panel { display: none; }\
            x-panel:defined { display: block; }\
            x-unreg:not(:defined) { display: none; }\
            .permalink { opacity: 0; }\
            .chip { display: inline-flex; }\
            .gap-left { display: inline-block; margin-left: 6px; }\
            </style></head><body>\
            <h3><a class='permalink' href='#sec' aria-hidden='true'>#</a>Server-side search</h3>\
            <p id='sec'><span>or 9 x</span><b class='gap-left'>$1.21</b>.</p>\
            <p>Badge: <span class='chip'><span>Alpha</span><span>Beta</span></span> end</p>\
            <x-panel>Upgraded Content</x-panel>\
            <x-unreg>Unupgraded Skeleton</x-unreg>\
            <iframe srcdoc='<p><span>Frame</span> <b>Inline</b></p>'></iframe>\
            <script>\
                customElements.define('x-panel', class extends HTMLElement {});\
            </script>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let md = page.export_rendered_markdown(None);
        assert!(
            md.contains("### Server-side search") && !md.contains("[\\#]"),
            "opacity:0 + aria-hidden permalink must not pollute heading: {md}"
        );
        assert!(
            md.contains("or 9 x **\\$1.21**."),
            "margin-left on inline <b> must separate words without trailing gap before '.': {md}"
        );
        assert!(
            md.contains("Badge: Alpha Beta end"),
            "inline-flex stays inline-level while spacing its flex-row children: {md}"
        );
        assert!(
            md.contains("Upgraded Content") && !md.contains("Unupgraded Skeleton"),
            ":defined / :not(:defined) must reflect customElements.define: {md}"
        );
        assert!(
            md.contains("Frame **Inline**"),
            "uncascaded iframe subdocuments must keep inline spans inline: {md}"
        );
    }

    #[tokio::test]
    async fn ancestor_inline_display_none_and_hidden_suppress_tabpanel_disclosures() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html style='visibility:hidden'><head><style>\
            body { visibility: visible; }\
            .inactive-tab { display: none; }\
            </style></head><body>\
            <main>\
                <div class='demo-box'>\
                    <table><colgroup><col><col></colgroup><thead><tr><th>Name</th><th>Salary</th></tr></thead></table>\
                    <table><colgroup><col><col></colgroup><tbody><tr><td>Jane</td><td>23000</td></tr></tbody></table>\
                    <div class='code-drawer' style='display: none'>\
                        <div class='tabs'><div role='tabpanel'><pre><code>const leakedDemoSource = 1;</code></pre></div></div>\
                    </div>\
                </div>\
                <div role='tabpanel' hidden>Hidden Attribute Tab</div>\
                <button aria-expanded='false' aria-controls='suppressed-panel'>Toggle</button>\
                <section id='suppressed-panel' style='display:none'>Inline Suppressed Controlled</section>\
                <div class='inactive-tab' role='tabpanel'>Stylesheet Tab Prose</div>\
            </main>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let md = page.export_rendered_markdown(None);
        assert!(
            md.contains("| Name | Salary |\n| --- | --- |\n| Jane | 23000 |"),
            "split header/body tables with colgroup under root visibility veil must join into GFM pipe table: {md}"
        );
        assert!(
            !md.contains("leakedDemoSource")
                && !md.contains("Hidden Attribute Tab")
                && !md.contains("Inline Suppressed Controlled"),
            "inline display:none on ancestor or [hidden] must suppress disclosure unveiling: {md}"
        );
        assert!(
            md.contains("Stylesheet Tab Prose"),
            "CSS-class-only tabpanel without author suppression remains unveiled: {md}"
        );
    }

    #[tokio::test]
    async fn flex_item_blockification_and_visually_clipped_duplicate_label_dedup() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><head><style>\
            .vh { position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0, 0, 0, 0); }\
            </style></head><body>\
            <div style='display:flex'><a id='fx' href='https://example.test/x'><span>A</span> B</a></div>\
            <p><a href='https://example.test/products' title='Explore products'>Explore products<span class='vh'> Explore products</span></a></p>\
            <p><a href='https://example.test/rust'>Read more<span class='vh'> about Rust 2.0</span></a></p>\
            <p><a href='https://example.test/search'><svg aria-hidden='true'></svg><span class='vh'>Search</span></a></p>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let disp = page.evaluate("getComputedStyle(document.getElementById('fx')).display");
        assert_eq!(
            disp,
            serde_json::json!("block"),
            "flex child anchor must blockify in CSSOM"
        );
        let md = page.export_rendered_markdown(None);
        assert!(
            md.contains("[A B](https://example.test/x)"),
            "flex child anchor must keep authored inline flow inside Markdown link: {md}"
        );
        assert!(
            md.contains("[Explore products](https://example.test/products \"Explore products\")")
                && !md.contains("Explore products Explore products"),
            "1px visually-clipped duplicate label inside link must be deduplicated: {md}"
        );
        assert!(
            md.contains("[Read more about Rust 2.0](https://example.test/rust)"),
            "non-duplicate visually-clipped disambiguating suffix must be preserved: {md}"
        );
        assert!(
            md.contains("[Search](https://example.test/search)"),
            "icon-only link must preserve visually-clipped accessible name: {md}"
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn iframe_subdocument_css_cascade_and_visibility_propagation() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><body>\
            <h1>Outer Heading</h1>\
            <iframe id='f1' srcdoc=\"<!doctype html><html><head><style>.secret { display: none; } .ghost { visibility: hidden; }</style></head><body><p>Visible Frame Paragraph</p><p class='secret'>Frame Stylesheet Secret</p><p style='display:none'>Frame Inline None</p><p class='ghost'>Frame Ghost Text</p></body></html>\"></iframe>\
            <iframe id='f2' style='visibility:hidden' srcdoc=\"<!doctype html><html><body><p>Hidden Outer Frame Child</p></body></html>\"></iframe>\
            <iframe id='f3' style='display:none' srcdoc=\"<!doctype html><html><body><p>Display None Frame Child</p></body></html>\"></iframe>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let md = page.export_rendered_markdown(None);
        assert!(
            md.contains("Outer Heading") && md.contains("Visible Frame Paragraph"),
            "visible outer and iframe content must render: {md}"
        );
        assert!(
            !md.contains("Frame Stylesheet Secret")
                && !md.contains("Frame Inline None")
                && !md.contains("Frame Ghost Text")
                && !md.contains("Hidden Outer Frame Child")
                && !md.contains("Display None Frame Child"),
            "iframe stylesheet/inline display:none, visibility:hidden, and outer hidden iframes must not leak: {md}"
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn select_and_option_live_selection_mutations_export_cleanly() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><body>\
            <p>Sort: <select id='s1'><option>Relevance</option><option>Newest</option></select></p>\
            <p>Empty: <select id='s2'><option selected>Alpha</option><option>Beta</option></select></p>\
            <p>Added: <select id='s3'><option>Initial</option></select></p>\
            <script>\
                document.getElementById('s1').options[1].selected = true;\
                document.getElementById('s2').selectedIndex = -1;\
                const opt = new Option('Dynamic Winner', 'dw', false, true);\
                document.getElementById('s3').add(opt);\
            </script>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let md = page.export_rendered_markdown(None);
        assert!(
            md.contains("Relevance") && md.contains("Newest"),
            "select options must remain exported cleanly: {md}"
        );
        assert!(
            md.contains("Alpha") && md.contains("Beta"),
            "all non-hidden select options remain exported: {md}"
        );
        assert!(
            md.contains("Initial") && md.contains("Dynamic Winner"),
            "select.add(new Option(..., true)) must appear in exported options: {md}"
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn parser_iframe_dcl_onload_and_inline_margin_boundaries() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><head><style>\
            .gap { margin-left: 5px; }\
            .contents-wrap { display: contents; margin-left: 8px; }\
            .kern { margin-left: 1px; }\
            </style></head><body>\
            <p><small>$</small><b class='gap'>10</b><span>.90</span></p>\
            <p><span>or 9 x</span><b class='gap'>$1.21</b></p>\
            <p><span>pre</span><span class='contents-wrap'>fix</span></p>\
            <p><span>ker</span><span class='kern'>ning</span></p>\
            <iframe srcdoc=\"<html><body onload='document.getElementById(&quot;out&quot;).textContent=&quot;Frame Onload Ready&quot;'><div id='out'>Pending</div><script>document.addEventListener('DOMContentLoaded',function(){var p=document.createElement('p');p.textContent='Frame DCL Item';document.body.appendChild(p);});</script></body></html>\"></iframe>\
            <table><tbody><tr aria-hidden='true'><td colspan='2'></td></tr><tr><td>AlphaCard</td><td>BetaCard</td></tr></tbody></table>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();
        let md = page.export_rendered_markdown(None);
        assert!(
            md.contains("\\$**10**.90") || md.contains("$**10**.90"),
            "currency prefix before inline margin digit must remain contiguous: {md}"
        );
        assert!(
            md.contains("or 9 x **\\$1.21**") || md.contains("or 9 x **$1.21**"),
            "plain display:inline margin-left >= 3px must separate words and allow native bold: {md}"
        );
        assert!(
            md.contains("prefix") && md.contains("kerning"),
            "display:contents and 1px optical kerning must not split words: {md}"
        );
        assert!(
            md.contains("Frame Onload Ready")
                && md.contains("Frame DCL Item")
                && !md.contains("Pending"),
            "initial parser-built iframe must auto-register and run DCL + onload before Page::navigate finishes: {md}"
        );
        assert!(
            md.contains("AlphaCard") && md.contains("BetaCard") && !md.contains("<table"),
            "headerless layout table with empty aria-hidden colspan spacer must not fall back to raw HTML table: {md}"
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn round15_padding_box_clip_cell_cascade_forwarded_slots_and_batched_io() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html style='visibility:hidden'><head><style>\
            .reveal { display: block; }\
            .aspect { height: 0; padding-bottom: 56.25%; overflow: hidden; }\
            .zero-measure { height: 0; overflow: hidden; }\
            </style></head><body>\
            <main>\
                <pre><code>plain code block</code></pre>\
                <table>\
                    <thead><tr><th>Feature</th><th>Status</th></tr></thead>\
                    <tbody><tr>\
                        <td><div class='aspect'>Aspect Ratio Cell</div><div class='zero-measure'>Zero Measure Noise</div></td>\
                        <td><div hidden class='reveal'>Stylesheet Cell</div> <div style='display:none; display:inline'>Cascade Cell</div></td>\
                    </tr></tbody>\
                </table>\
                <div id='outer-host'><span>Forwarded A</span><span>Forwarded B</span></div>\
                <div id='lazy-mount'></div>\
            </main>\
            <script>\
                const outer = document.getElementById('outer-host');\
                const outerSr = outer.attachShadow({ mode: 'open' });\
                outerSr.innerHTML = '<div id=\"inner-host\"><slot></slot></div>';\
                const inner = outerSr.getElementById('inner-host');\
                const innerSr = inner.attachShadow({ mode: 'open' });\
                innerSr.innerHTML = '<slot></slot>';\
                const mount = document.getElementById('lazy-mount');\
                let callbacks = 0;\
                let cancelledFired = false;\
                let visFlag = false;\
                const io = new IntersectionObserver((entries) => {\
                    callbacks++;\
                    for (const e of entries) {\
                        if (e.target.id === 'cancelled-item') cancelledFired = true;\
                        if (e.isVisible) visFlag = true;\
                        if (e.isIntersecting && e.target.dataset.idx === '319' && !e.target.firstChild) {\
                            const pre = document.createElement('pre');\
                            const code = document.createElement('code');\
                            code.className = 'language-tsx';\
                            code.textContent = 'type ProFormInstance = { getFieldsFormatValue(): any };';\
                            pre.appendChild(code);\
                            e.target.appendChild(pre);\
                        }\
                    }\
                }, { trackVisibility: true, delay: 100 });\
                const cancelled = document.createElement('div');\
                cancelled.id = 'cancelled-item';\
                mount.appendChild(cancelled);\
                io.observe(cancelled);\
                io.unobserve(cancelled);\
                for (let i = 0; i < 320; i++) {\
                    const item = document.createElement('div');\
                    item.dataset.idx = String(i);\
                    mount.appendChild(item);\
                    io.observe(item);\
                }\
                window.__ioStats = () => ({ callbacks, cancelledFired, visFlag });\
            </script>\
            </body></html>";
        let url = format!("data:text/html,{html}");
        page.navigate(&url).await.unwrap();

        let stats = page.evaluate("window.__ioStats()");
        assert_eq!(
            stats["cancelledFired"],
            serde_json::json!(false),
            "synchronous observe+unobserve must not deliver entry: {stats}"
        );
        assert_eq!(
            stats["visFlag"],
            serde_json::json!(true),
            "trackVisibility:true must populate entry.isVisible: {stats}"
        );
        assert!(
            stats["callbacks"].as_u64().unwrap_or(999) <= 4,
            "320 initial observations must be batched per observer turn: {stats}"
        );

        let scoped_md = page.export_rendered_markdown(Some("main"));
        assert!(
            scoped_md.contains("```text\nplain code block\n```"),
            "unfenced pre>code must default to ```text info string: {scoped_md}"
        );
        assert!(
            scoped_md.contains("Aspect Ratio Cell") && !scoped_md.contains("Zero Measure Noise"),
            "padding-bottom aspect-ratio box in cell must survive while 0-padding measure box clips: {scoped_md}"
        );
        assert!(
            scoped_md.contains("Stylesheet Cell") && scoped_md.contains("Cascade Cell"),
            "author CSS and inline cascade overrides in table cells must survive: {scoped_md}"
        );
        assert!(
            scoped_md.contains("Forwarded A") && scoped_md.contains("Forwarded B"),
            "forwarded nested shadow <slot> siblings must project in order: {scoped_md}"
        );
        assert!(
            scoped_md
                .contains("```tsx\ntype ProFormInstance = { getFieldsFormatValue(): any };\n```"),
            "320th IntersectionObserver target beyond old 256 cap must mount its code block: {scoped_md}"
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn round16_iframe_external_css_nested_base_shadow_frames_and_data_urls() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let _net = crate::page::tests::net_test_guard();

        async fn spawn_static_server(routes: Vec<(&'static str, &'static str, String)>) -> u16 {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let routes = routes.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let (status, ct, body) = routes
                            .iter()
                            .find(|(p, _, _)| *p == path)
                            .map(|(_, ct, b)| ("200 OK", *ct, b.as_str()))
                            .unwrap_or(("404 Not Found", "text/plain", "not found"));
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            });
            port
        }

        let xport = spawn_static_server(vec![
            (
                "/xorigin-frameset.html",
                "text/html; charset=utf-8",
                "<!doctype html><html><head><title>FS</title></head>\
                 <frameset cols='100%'><frame src='pane.html'></frameset></html>"
                    .to_string(),
            ),
            (
                "/pane.html",
                "text/html; charset=utf-8",
                "<!doctype html><html><body><p>Frameset Pane Content</p>\
                 <img src='hero.png' alt='PaneHero'></body></html>"
                    .to_string(),
            ),
        ])
        .await;

        let main_html = format!(
            "<!doctype html><html><body>\
             <div id='shadow-widget'></div>\
             <iframe src='data:text/html;charset=utf-8,%3Clink%20rel%3D%22stylesheet%22%20href%3D%22data%3Atext%2Fcss%2C.data-hide%7Bdisplay%3Anone%7D%22%3E%3Cp%3EData%20Iframe%20Visible%3C%2Fp%3E%3Cp%20class%3D%22data-hide%22%3EData%20Iframe%20Hidden%3C%2Fp%3E'></iframe>\
             <iframe id='dyn-sd' srcdoc='<p>Initial Srcdoc</p>'></iframe>\
             <iframe src='http://127.0.0.1:{xport}/xorigin-frameset.html'></iframe>\
             <script>\
               const host = document.getElementById('shadow-widget');\
               const sr = host.attachShadow({{ mode: 'closed' }});\
               const f = document.createElement('iframe');\
               f.src = '/sub/frame.html';\
               sr.appendChild(f);\
               document.getElementById('dyn-sd').srcdoc = '<p>Updated Srcdoc</p>';\
             </script>\
             </body></html>"
        );

        let port = spawn_static_server(vec![
            ("/index.html", "text/html; charset=utf-8", main_html),
            (
                "/sub/frame.html",
                "text/html; charset=utf-8",
                "<!doctype html><html style='visibility:hidden'><head>\
                 <base href='/assets/'>\
                 <link rel='stylesheet' href='frame.css'>\
                 </head><body>\
                 <header>Subframe Header</header>\
                 <body-card id=':r1:'>Pending Colon ID</body-card>\
                 <p class='ext-secret'>External CSS Secret</p>\
                 <a href='doc.pdf'>Asset Doc</a>\
                 <iframe src='leaf.html'></iframe>\
                 <script>\
                   const el = document.getElementById(':r1:');\
                   if (el && el.tagName === 'BODY-CARD') el.textContent = 'React Colon ID Ready';\
                 </script>\
                 </body></html>"
                    .to_string(),
            ),
            (
                "/assets/frame.css",
                "text/css; charset=utf-8",
                ".ext-secret { display: none; }".to_string(),
            ),
            (
                "/assets/leaf.html",
                "text/html; charset=utf-8",
                "<!doctype html><html><body><p>Nested Base Leaf Ready</p></body></html>"
                    .to_string(),
            ),
        ])
        .await;

        let mut page = crate::page::tests::test_page();
        page.navigate(&format!("http://127.0.0.1:{port}/index.html"))
            .await
            .unwrap();

        let md = page
            .wait_for_rendered_markdown(None, std::time::Duration::from_secs(3))
            .await;

        assert!(
            md.contains("Subframe Header") && md.contains("React Colon ID Ready"),
            "closed-shadow iframe, <header>, <body-card>, subdoc root veil, and getElementById(':r1:') must survive: {md}"
        );
        assert!(
            !md.contains("External CSS Secret") && !md.contains("Pending Colon ID"),
            "external <link rel='stylesheet'> inside iframe must hide .ext-secret: {md}"
        );
        assert!(
            md.contains(&format!(
                "[Asset Doc](http://127.0.0.1:{port}/assets/doc.pdf)"
            )),
            "iframe <base href='/assets/'> must govern relative links in LiveDom: {md}"
        );
        assert!(
            md.contains("Nested Base Leaf Ready"),
            "nested iframe relative src must resolve against parent iframe baseURI: {md}"
        );
        assert!(
            md.contains("Data Iframe Visible") && !md.contains("Data Iframe Hidden"),
            "data:text/html iframe and data:text/css stylesheet link must decode and cascade: {md}"
        );
        assert!(
            md.contains("Updated Srcdoc") && !md.contains("Initial Srcdoc"),
            "mutating iframe.srcdoc on a connected iframe must reload subdocument: {md}"
        );
        assert!(
            md.contains("Frameset Pane Content")
                && md.contains(&format!("![PaneHero](http://127.0.0.1:{xport}/hero.png)")),
            "cross-origin <frameset><frame> subdocument must load and inline with its base URL: {md}"
        );

        let exported = page.export_rendered_dom(&diting_dom::DomExportOptions::html_document());
        assert!(
            exported.inlined_frames >= 4
                && exported.html.contains("Frameset Pane Content")
                && exported.html.contains("Nested Base Leaf Ready"),
            "HTML document export must inline Shadow DOM, nested, and <frame> subdocuments: inlined={}, html={}",
            exported.inlined_frames,
            exported.html
        );
    }

    #[tokio::test]
    async fn round18_empty_selector_returns_empty_and_emits_fragment_anchors() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><body>\
            <nav><a href='%23target-sec'>Jump</a></nav>\
            <section id='target-sec'><h2>Section Body</h2></section>\
            </body></html>";
        page.navigate(&format!("data:text/html,{html}"))
            .await
            .expect("navigate");

        let empty_md = page.export_rendered_markdown(Some("#does-not-exist"));
        assert!(
            empty_md.is_empty(),
            "non-matching selector must return empty markdown instead of falling back to <body>, got: {empty_md:?}"
        );

        let full_md = page.export_rendered_markdown(None);
        assert!(
            full_md.contains("[Jump](#target-sec)")
                && full_md.contains("<span id=\"target-sec\"></span>"),
            "in-page fragment target anchor must be emitted in live markdown: {full_md}"
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn round26_semantic_fieldset_legend_checkbox_toggle_and_nav_submenu_visibility() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><head><style>\
            .drop { display: none; }\
            .vhidden { visibility: hidden; }\
            </style></head><body>\
            <header>\
                <nav>\
                    <ul>\
                        <li><a href='/browse'>Browse</a>\
                            <ul class='drop'>\
                                <li><a href='/bookmarks'>Bookmarks</a></li>\
                                <li><a href='/tags'>Tags</a></li>\
                            </ul>\
                        </li>\
                        <li><a href='/about'>About</a>\
                            <ul class='vhidden'>\
                                <li><a href='/donate'>Donate</a></li>\
                            </ul>\
                        </li>\
                        <li>Login\
                            <ul class='drop'>\
                                <li><form><input type='password'><a href='/forgot'>Forgot Password</a></form></li>\
                            </ul>\
                        </li>\
                        <li>HiddenAttr\
                            <ul class='drop' hidden><li><a href='/h'>Attr Hidden Submenu</a></li></ul>\
                        </li>\
                        <li>InlineHidden\
                            <ul style='display:none'><li><a href='/i'>Inline Hidden Submenu</a></li></ul>\
                        </li>\
                        <li>AriaHidden\
                            <ul class='drop' aria-hidden='true'><li><a href='/a'>Aria Hidden Submenu</a></li></ul>\
                        </li>\
                    </ul>\
                </nav>\
                <ul role='menubar'>\
                    <li><a href='#'>Quick links</a>\
                        <div class='drop'>\
                            <div class='ptr'>PointerNoise</div>\
                            <ul role='menu'>\
                                <li><a href='/unanswered'>Unanswered topics</a></li>\
                                <li><a href='/active'>Active topics</a></li>\
                            </ul>\
                        </div>\
                    </li>\
                </ul>\
            </header>\
            <div>\
                <input type='checkbox' id='menu-cb'>\
                <label for='menu-cb'>Main menu</label>\
                <div class='vhidden'>\
                    <ul>\
                        <li><a href='/recent'>Recent changes</a></li>\
                        <li><a href='/random'>Random page</a></li>\
                    </ul>\
                </div>\
            </div>\
            <div>\
                <input type='checkbox' id='prefs-cb'>\
                <label for='prefs-cb'>Appearance</label>\
                <div class='vhidden'><input type='radio' name='theme'>Dark Mode Only</div>\
            </div>\
            <main>\
                <form>\
                    <fieldset><legend class='drop'>Enter search criteria</legend><input type='text'></fieldset>\
                    <fieldset><legend hidden>Hidden Attr Legend</legend></fieldset>\
                </form>\
                <div class='drop'><ul><li><a href='/modal'>Non-Nav Body Dropdown</a></li></ul></div>\
            </main>\
            </body></html>";
        page.navigate(&format!("data:text/html,{html}"))
            .await
            .expect("navigate");
        let md = page.export_rendered_markdown(None);
        for want in [
            "Enter search criteria",
            "Bookmarks",
            "Tags",
            "Donate",
            "Unanswered topics",
            "Active topics",
            "Recent changes",
            "Random page",
        ] {
            assert!(
                md.contains(want),
                "expected semantic nav/legend {want:?} in: {md}"
            );
        }
        for forbid in [
            "Forgot Password",
            "Attr Hidden Submenu",
            "Inline Hidden Submenu",
            "Aria Hidden Submenu",
            "PointerNoise",
            "Dark Mode Only",
            "Hidden Attr Legend",
            "Non-Nav Body Dropdown",
        ] {
            assert!(!md.contains(forbid), "must suppress {forbid:?} in: {md}");
        }
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn round27_flex_row_block_outer_children_and_block_card_links() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><head><style>\
            .cta-row { display: flex; flex-direction: row; gap: 12px; }\
            .cta-btn { display: flex; align-items: center; }\
            .chip-row { display: flex; flex-direction: row; gap: 6px; }\
            .chip-inline { display: inline-flex; }\
            </style></head><body>\
            <main>\
                <div class='cta-row'>\
                    <a class='cta-btn' href='https://ex.test/products/'>Explore products</a>\
                    <a class='cta-btn' href='https://ex.test/pricing'>Find your plan</a>\
                </div>\
                <div class='chip-row'>\
                    <span>Alpha</span><span>Beta</span>\
                    <a class='chip-inline' href='https://ex.test/x'>X</a>\
                    <a class='chip-inline' href='https://ex.test/y'>Y</a>\
                </div>\
                <a href='https://ex.test/shows/demo'>\
                    <div>16</div>\
                    <h3>Demo Show</h3>\
                    <p>Full episode overview.</p>\
                </a>\
            </main>\
            </body></html>";
        page.navigate(&format!("data:text/html,{html}"))
            .await
            .expect("navigate");
        let md = page.export_rendered_markdown(None);
        assert!(
            md.contains(
                "[Explore products](https://ex.test/products/)\n\n[Find your plan](https://ex.test/pricing)"
            ),
            "display:flex children in flex-row must preserve block boundaries: {md}"
        );
        assert!(
            md.contains("Alpha Beta [X](https://ex.test/x) [Y](https://ex.test/y)"),
            "inline / inline-flex children in flex-row must stay inline space-separated: {md}"
        );
        assert!(
            md.contains("[16<br>Demo Show<br>Full episode overview.](https://ex.test/shows/demo)"),
            "HTML5 block card link must emit one CommonMark link with <br>: {md}"
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn round28_hover_revealed_nav_dropdown_and_head_document_write() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><head><style>\
            .more-panel, .tip-panel, .login-panel, .modal-panel, .mobile-only { display: none; }\
            .sub-panel { visibility: hidden; }\
            .more-btn:hover .more-panel { display: block; }\
            .menu-wrap:focus-within > .sub-panel { visibility: visible; }\
            .tip-wrap:hover .tip-panel { display: block; }\
            .login-wrap:hover .login-panel { display: block; }\
            body.day-theme .theme-only { display: block; }\
            .theme-only { display: none; }\
            </style>\
            <script>document.write('<body class=\"day-theme\">');</script>\
            <script>document.write('<div id=\"head-nav\"><a href=\"https://ex.test/top\">TopWrittenNav</a></div>');</script>\
            </head><body>\
            <div class='theme-only'>ThemeBannerVisible</div>\
            <div class='more-btn'>\
                <a href='https://ex.test/more'>More</a>\
                <div class='more-panel'>\
                    <a href='https://ex.test/scholar'>Scholar</a>\
                    <a href='https://ex.test/live'>Live</a>\
                </div>\
            </div>\
            <div class='menu-wrap'>\
                <span>Topics</span>\
                <div class='sub-panel'>\
                    <a href='https://ex.test/science'>Science</a>\
                    <a href='https://ex.test/history'>History</a>\
                </div>\
            </div>\
            <div class='tip-wrap'>\
                <div class='tip-panel'><a href='https://ex.test/one'>SingleTipLink</a></div>\
            </div>\
            <div class='login-wrap'>\
                <div class='login-panel'>\
                    <a href='https://ex.test/reg'>RegisterHover</a>\
                    <a href='https://ex.test/help'>HelpHover</a>\
                    <form><input type='password'></form>\
                </div>\
            </div>\
            <div class='mobile-only'>\
                <div class='more-btn'>\
                    <div class='more-panel'>\
                        <a href='https://ex.test/m1'>MobileHoverOne</a>\
                        <a href='https://ex.test/m2'>MobileHoverTwo</a>\
                    </div>\
                </div>\
            </div>\
            <div class='modal-panel'>\
                <a href='https://ex.test/x1'>ModalLinkOne</a>\
                <a href='https://ex.test/x2'>ModalLinkTwo</a>\
            </div>\
            <div class='more-btn'>\
                <div class='more-panel' hidden>\
                    <a href='https://ex.test/h1'>AttrHiddenHoverOne</a>\
                    <a href='https://ex.test/h2'>AttrHiddenHoverTwo</a>\
                </div>\
            </div>\
            <main><p>MainBodyCopy</p></main>\
            </body></html>";
        page.navigate(&format!("data:text/html,{html}"))
            .await
            .expect("navigate");
        let md = page.export_rendered_markdown(None);
        for want in [
            "TopWrittenNav",
            "ThemeBannerVisible",
            "Scholar",
            "Live",
            "Science",
            "History",
            "MainBodyCopy",
        ] {
            assert!(md.contains(want), "expected {want:?} in: {md}");
        }
        assert!(
            md.find("TopWrittenNav").unwrap() < md.find("MainBodyCopy").unwrap(),
            "head-script document.write() body markup must precede main body: {md}"
        );
        for forbid in [
            "SingleTipLink",
            "RegisterHover",
            "HelpHover",
            "MobileHoverOne",
            "MobileHoverTwo",
            "ModalLinkOne",
            "ModalLinkTwo",
            "AttrHiddenHoverOne",
            "AttrHiddenHoverTwo",
        ] {
            assert!(!md.contains(forbid), "must suppress {forbid:?} in: {md}");
        }
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn round30_nested_nav_submenu_preserves_intermediate_links() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><head><style>\
            .submenu-wrapper { display: none; }\
            </style></head><body>\
            <header><nav><ul>\
              <li><a href='#'>More Sports</a>\
                <div class='submenu-wrapper'>\
                  <ul>\
                    <li><a href='https://ex.test/mlb'>MLB</a>\
                      <div class='submenu-wrapper'>\
                        <ul><li><a href='https://ex.test/mlb/scores'>MLB Scores</a></li></ul>\
                      </div>\
                    </li>\
                    <li><a href='https://ex.test/soccer'>Soccer</a>\
                      <div class='submenu-wrapper'>\
                        <ul><li><a href='https://ex.test/soccer/scores'>Soccer Scores</a></li></ul>\
                      </div>\
                    </li>\
                    <li><a href='https://ex.test/tennis'>Tennis</a></li>\
                  </ul>\
                </div>\
              </li>\
            </ul></nav></header>\
            <main><p>Headline</p></main>\
            </body></html>";
        page.navigate(&format!("data:text/html,{html}"))
            .await
            .expect("navigate");
        let md = page.export_rendered_markdown(None);
        for want in [
            "[MLB](https://ex.test/mlb)",
            "[MLB Scores](https://ex.test/mlb/scores)",
            "[Soccer](https://ex.test/soccer)",
            "[Soccer Scores](https://ex.test/soccer/scores)",
            "[Tennis](https://ex.test/tennis)",
            "Headline",
        ] {
            assert!(md.contains(want), "expected {want:?} in: {md}");
        }
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn round32_aria_hidden_tiny_low_opacity_probe_suppressed() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><head><style>\
            .probe { position: absolute; width: 1px; height: 1px; opacity: 0.01; }\
            .visible-card { opacity: 0.9; }\
            .aria-only { position: relative; opacity: 0.5; }\
            </style></head><body>\
            <div class='probe' aria-hidden='true'>Test: css-probe-leak</div>\
            <div class='probe'>NonAriaTinyVisible</div>\
            <div class='aria-only' aria-hidden='true'>VisibleBadge</div>\
            <main><p class='visible-card'>Real Store Content</p></main>\
            </body></html>";
        page.navigate(&format!("data:text/html,{html}"))
            .await
            .expect("navigate");
        let md = page.export_rendered_markdown(None);
        assert!(
            !md.contains("css-probe-leak"),
            "1px x 1px opacity<=0.01 aria-hidden probe must be suppressed: {md}"
        );
        assert!(
            md.contains("Real Store Content") && md.contains("VisibleBadge"),
            "normal visible content must remain intact: {md}"
        );
    }
}
