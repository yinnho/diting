use diting_dom::{DomReadView, NodeData, NodeId, parse_html};
use diting_html2md::{
    Converter, Dom, NodeKind, Options, chunk_cited_markdown, convert, fold_reference_links,
    parse_srcset,
};

struct ViewDom<'a> {
    view: &'a DomReadView<'a>,
}

impl Dom for ViewDom<'_> {
    type NodeId = NodeId;

    fn node_kind(&self, node: Self::NodeId) -> NodeKind<'_> {
        let Some(n) = self.view.get(node) else {
            return NodeKind::Other;
        };
        match &n.data {
            NodeData::Document | NodeData::DocumentFragment => NodeKind::Document,
            NodeData::Element { name, .. } => NodeKind::Element(name.local.as_str()),
            NodeData::Text { contents } => NodeKind::Text(contents.as_str()),
            _ => NodeKind::Other,
        }
    }

    fn first_child(&self, node: Self::NodeId) -> Option<Self::NodeId> {
        self.view.get(node)?.first_child
    }

    fn next_sibling(&self, node: Self::NodeId) -> Option<Self::NodeId> {
        self.view.get(node)?.next_sibling
    }

    fn attribute(&self, node: Self::NodeId, name: &str) -> Option<&str> {
        self.view.get(node)?.get_attribute(name)
    }

    fn control_value(&self, node: Self::NodeId) -> Option<&str> {
        self.view.get(node)?.live_value()
    }
}

fn md(fragment: &str) -> String {
    md_with(fragment, Options::default())
}

fn md_with(fragment: &str, options: Options) -> String {
    let html = format!("<!doctype html><html><body><div id='root'>{fragment}</div></body></html>");
    let dom = parse_html(&html);
    let root = dom.query_selector("#root").unwrap().unwrap();
    let view = dom.read_view();
    Converter::new(options).convert(&ViewDom { view: &view }, root)
}

#[test]
fn headings_lists_quotes_and_commonmark_escapes() {
    assert_eq!(
        md("<h1>Title</h1><p>First<br>Second</p><hr><blockquote><p>Quoted</p></blockquote>"),
        "# Title\n\nFirst  \nSecond\n\n---\n\n> Quoted"
    );
    assert_eq!(
        md("<ul><li>One</li><li>Two<ul><li>Nested</li></ul></li></ul>"),
        "- One\n- Two\n  - Nested"
    );
    assert_eq!(
        md("<ol start='3'><li><p>Loose A</p><p>More</p></li><li>Loose B</li></ol>"),
        "3. Loose A\n\n   More\n\n4. Loose B"
    );
    assert_eq!(
        md(
            "<p>12. [x] *y* _z_ `a` &lt;tag&gt; &amp;copy;</p><p># heading</p><p>- item</p><p>!<a href='/'>link</a></p>"
        ),
        "12\\. \\[x] \\*y\\* \\_z\\_ &#96;a&#96; \\<tag\\> &amp;copy;\n\n\\# heading\n\n\\- item\n\n\\![link](/)"
    );
}

#[test]
fn inline_boundaries_intraword_delimiters_and_adjacent_code_spans() {
    assert_eq!(
        md("<p>or 9 x<b>$1.21</b></p>"),
        "or 9 x<strong>\\$1.21</strong>"
    );
    assert_eq!(
        md("<p><strong><em>a</em><sup><em>b</em></sup>c</strong>after</p>"),
        "<strong>*a*<sup>*b*</sup>c</strong>after"
    );
    assert_eq!(
        md("<p><code>first</code><code>second</code> and <code>`ticks`</code></p>"),
        "`first`<code>second</code> and `` `ticks` ``"
    );
    assert_eq!(
        md("<pre><code class='language-rust'>fn main() {\n    println!(\"hi\");\n}\n</code></pre>"),
        "```rust\nfn main() {\n    println!(\"hi\");\n}\n```"
    );
    let dom = parse_html("<!doctype html><html><body><div id='r'>a</div></body></html>");
    let root = dom.query_selector("#r").unwrap().unwrap();
    let view = dom.read_view();
    assert_eq!(convert(&ViewDom { view: &view }, root), "a");
}

#[test]
fn links_empty_anchors_nested_media_and_destination_escaping() {
    assert_eq!(
        md(
            "<p><a href='/a(1)' title='Say \"hi\"'>go</a> <a href='/b(unbalanced'>u</a> <a href='/empty'></a> <a href='javascript:alert(1)'>safe</a></p>"
        ),
        "[go](/a(1) \"Say \\\"hi\\\"\") [u](/b%28unbalanced) [](/empty) safe"
    );
    assert_eq!(
        md("<p><a href='/outer'>Watch <video src='/clip.mp4'></video></a></p>"),
        "[Watch Video (/clip.mp4)](/outer)"
    );
}

#[test]
fn gfm_tables_presentational_tables_and_structural_html_fallback() {
    assert_eq!(
        md(
            "<table><thead><tr><th align='left'>Name</th><th align='right'>Score</th></tr></thead><tbody><tr><td>a|b</td><td><code>c|d</code></td></tr></tbody></table>"
        ),
        "| Name | Score |\n| :--- | ---: |\n| a\\|b | `c\\|d` |"
    );
    assert_eq!(
        md("<table><tr><td>one</td><td>two</td></tr><tr><td>three</td><td>four</td></tr></table>"),
        "|  |  |\n| --- | --- |\n| one | two |\n| three | four |"
    );
    assert_eq!(
        md(
            "<table role='presentation'><tr><td>before</td><td><table><tr><th>K</th><th>V</th></tr><tr><td>1</td><td>2</td></tr></table></td><td>after</td></tr></table>"
        ),
        "before\n\n| K | V |\n| --- | --- |\n| 1 | 2 |\n\nafter"
    );
    assert_eq!(
        md(
            "<table><colgroup span='2'></colgroup><thead><tr><th scope='colgroup' colspan='2'>Pair</th></tr></thead><tbody><tr><td>A</td><td>B</td></tr></tbody></table>"
        ),
        "| Pair |  |\n| --- | --- |\n| A | B |"
    );
    let unbounded = md(
        "<table><colgroup span='2'></colgroup><thead><tr><th scope='colgroup'>K</th><th>V</th></tr></thead><tbody><tr><td rowspan='0'>A</td><td>B</td></tr></tbody></table>",
    );
    assert!(
        unbounded.contains("<table>")
            && unbounded.contains("rowspan=\"0\"")
            && !unbounded.contains("</col>"),
        "unbounded rowspan=0 table must preserve structure via HTML fallback: {unbounded}"
    );
    let with_list =
        md("<table><tr><th>Col</th></tr><tr><td><ul><li>Item</li></ul></td></tr></table>");
    assert!(
        with_list.contains("<table>") && with_list.contains("<ul><li>Item</li></ul>"),
        "block content inside cell must fall back to HTML table: {with_list}"
    );
    assert_eq!(
        md_with(
            "<table><tr><th>Heading</th></tr><tr><td>visible<em>deep</em></td></tr></table>",
            Options {
                max_depth: 6,
                ..Options::default()
            }
        ),
        "| Heading |\n| --- |\n| visible |"
    );
}

#[test]
fn accessible_fallback_labels_aria_hidden_inheritance_and_controls() {
    assert_eq!(
        md(
            "<div title='Tools'><button aria-label='Save'></button><button aria-hidden='true' aria-label='Hidden'></button><span role='button' aria-label='Act'></span><a href='/save' aria-label='Save Link'></a></div>"
        ),
        "[Save Link](/save)"
    );
    assert_eq!(
        md(
            "<p><svg><title>Chart title</title></svg> <span aria-hidden='true'><span role='img' aria-label='Ignored'></span>/</span></p>"
        ),
        "Chart title /"
    );
    let html = "<!doctype html><html><body><div id='r'><input id='t' value='stale'><input type='checkbox' checked><textarea id='ta'>old</textarea></div></body></html>";
    let dom = parse_html(html);
    let t = dom.query_selector("#t").unwrap().unwrap();
    let ta = dom.query_selector("#ta").unwrap().unwrap();
    dom.with_node_mut(t, |n| n.set_live_value("fresh".into()));
    dom.with_node_mut(ta, |n| n.set_live_value("edited notes".into()));
    let r = dom.query_selector("#r").unwrap().unwrap();
    let view = dom.read_view();
    let out = convert(&ViewDom { view: &view }, r);
    assert!(
        out.contains("fresh")
            && out.contains("☑")
            && out.contains("edited notes")
            && !out.contains("stale")
            && !out.contains("old"),
        "live form values must win: {out}"
    );
}

#[test]
fn responsive_srcset_math_verbatim_and_semantic_mathml_dedup() {
    let parsed =
        parse_srcset("https://cdn.example/c_fill,w_640/p.jpg 1x, invalid.jpg +2x, /hi.jpg 2x");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].url, "https://cdn.example/c_fill,w_640/p.jpg");
    assert_eq!(parsed[1].url, "/hi.jpg");
    assert_eq!(
        md(
            "<img alt='Chart' data-srcset='javascript:bad() 1x' srcset='/small.png 1x, /large.png 2x'>"
        ),
        "![Chart](/large.png)"
    );
    let dedup = md(
        "<p>Point is <span class='any-renderer'><span><math><mn>1</mn><mo>/</mo><mn>72</mn></math></span><span aria-hidden='true'>1/72</span></span> inch.</p>",
    );
    assert_eq!(dedup.matches("72").count(), 1, "{dedup}");
    let tex = md(r"<p>\(\verb|$|\) and \(x_1 + y_1\)</p>");
    assert!(tex.contains("$x_1 + y_1$"), "{tex}");
}

#[test]
fn referenced_fragment_anchors_and_percent_decoded_targets() {
    let out = md(
        "<p><a href='#%C3%A9t%C3%A9'>Jump</a> <a href='#usage'>Go</a></p><h2 id='été'>Summer</h2><h2 id='usage'>Usage <a href='#usage' aria-label='Copy anchor to Usage'><svg></svg></a></h2><h2 id='unused'>Unused</h2>",
    );
    assert!(
        out.contains("<span id=\"été\"></span>\n\n## Summer")
            && out.contains("<span id=\"usage\"></span>\n\n## Usage")
            && !out.contains("Copy anchor to Usage")
            && !out.contains("id=\"unused\""),
        "only referenced targets emit anchors before headings without permalink noise: {out}"
    );
}

#[test]
fn decimals_empty_heading_anchors_and_picture_sources_follow_standards() {
    assert_eq!(
        md(
            "<p>79.99</p><p>9) item</p><table><tr><th>Protein</th></tr><tr><td>3.9</td></tr></table>"
        ),
        "79.99\n\n9\\) item\n\n| Protein |\n| --- |\n| 3.9 |"
    );
    assert_eq!(
        md("<h2><a href='#basic'><svg></svg></a>基本用法</h2><p><a href='#frag'></a>Body</p>"),
        "## 基本用法\n\nBody"
    );
    assert_eq!(
        md(
            "<picture><source type='video/mp4' srcset='/bad.mp4 2x'><source type='image/webp' srcset='/hero-1x.webp 1x, /hero-2x.webp 2x'><img src='/fallback.jpg' alt='Hero'></picture>"
        ),
        "![Hero](/hero-2x.webp)"
    );
    let source_attrs: Vec<&str> = diting_html2md::resource_url_attributes("source").collect();
    assert!(
        source_attrs.contains(&"srcset") && source_attrs.contains(&"data-srcset"),
        "source URL inventory must include srcset: {source_attrs:?}"
    );
}

#[test]
fn select_options_commonmark_ampersands_and_table_joins() {
    let sel = md(
        "<p>Sort by: <select><option value='name'>Alphabetical</option><option value='age'>Newest</option></select></p>",
    );
    assert!(
        sel.contains("Sort by:") && sel.contains("Alphabetical") && sel.contains("Newest"),
        "select must retain all non-hidden options: {sel}"
    );
    let multi = md("<select multiple><option>One</option><option>Two</option></select>");
    assert!(
        multi.contains("One") && multi.contains("Two"),
        "multiple select list-box must retain all options: {multi}"
    );

    assert_eq!(
        md(
            "<p>News &amp; Events &amp;copy; &amp;#123; &amp;#x1F;</p><p><a href='https://ex.com/s?a=1&amp;b=2&amp;copy=3' title='R&amp;D'>R &amp; D</a></p>"
        ),
        "News & Events &amp;copy; &amp;#123; &amp;#x1F;\n\n[R & D](https://ex.com/s?a=1&b=2&copy=3 \"R&D\")"
    );

    assert_eq!(
        md(
            "<table><thead><tr><th>Dessert</th><th>Calories</th></tr><tr class='progress'><th colspan='2'><div role='progressbar' aria-hidden='true'></div></th></tr></thead><tbody><tr><td>Frozen Yogurt</td><td>159</td></tr></tbody></table>"
        ),
        "| Dessert | Calories |\n| --- | --- |\n| Frozen Yogurt | 159 |"
    );

    assert_eq!(
        md(
            "<div class='hdr'><table><thead><tr><th>Name</th><th>Salary</th></tr></thead></table></div><div class='body'><table><tbody><tr><td>Jane</td><td>23000</td></tr><tr><td>Alisa</td><td>25000</td></tr></tbody></table></div>"
        ),
        "| Name | Salary |\n| --- | --- |\n| Jane | 23000 |\n| Alisa | 25000 |"
    );

    assert_eq!(
        md("<p>User <bdi>إيان</bdi>: 90 points; <bdo dir='rtl'>ABC</bdo></p>"),
        "User \u{2068}إيان\u{2069}: 90 points; \u{2068}\u{202e}ABC\u{202c}\u{2069}"
    );
    assert_eq!(
        md("<select><option label=''>Fallback Text</option></select>"),
        "Fallback Text"
    );
}

#[test]
fn aria_presentational_split_grid_tables_and_picture_source_media_queries() {
    let split_grid = md("<div role='grid'>\
            <div class='hdr'><table role='presentation'><thead role='rowgroup'><tr role='row'><th role='columnheader'>Order ID</th><th role='columnheader'>Customer</th></tr></thead><tbody><tr><td></td><td></td></tr></tbody></table></div>\
            <div class='body'><table role='presentation'><tbody role='rowgroup'><tr role='row'><td role='gridcell'>10248</td><td role='gridcell'>VINET</td></tr></tbody></table></div>\
         </div>");
    assert_eq!(
        split_grid,
        "| Order ID | Customer |\n| --- | --- |\n| 10248 | VINET |"
    );
    let grouped_grid = md("<div role='grid'>\
            <table role='presentation'><thead role='rowgroup'><tr role='row'><th role='columnheader'></th><th role='columnheader'>Order ID</th><th role='columnheader'>Customer</th></tr></thead><tbody><tr><td></td><td></td><td></td></tr></tbody></table>\
            <table role='presentation'><tbody role='rowgroup'><tr role='row'><td role='gridcell'><a href='#' title='Expanded'></a></td><td role='gridcell' colspan='2'>Ship Country: France</td></tr><tr role='row'><td role='gridcell'></td><td role='gridcell'>10248</td><td role='gridcell'>VINET</td></tr></tbody></table>\
         </div>");
    assert_eq!(
        grouped_grid,
        "| Order ID | Customer |\n| --- | --- |\n| Ship Country: France |  |\n| 10248 | VINET |"
    );
    assert_eq!(
        md("<table role='presentation'><tr><td>Layout A</td><td>Layout B</td></tr></table>"),
        "Layout A\n\nLayout B"
    );
    assert_eq!(
        md(
            "<picture><source media='(max-width: 759.98px)' srcset='/mobile_sp.webp 2x'><source media='(prefers-color-scheme: dark)' srcset='/dark.webp'><source media='print' srcset='/print.png'><source media='(min-width: 760px)' srcset='/desktop_pc.webp 1x, /desktop_pc_2x.webp 2x'><img src='/fallback.jpg' alt='Banner'></picture>"
        ),
        "![Banner](/desktop_pc_2x.webp)"
    );
    assert_eq!(
        md(
            "<picture><source media='(max-width: 759.98px)' srcset='/mobile.webp'><source media='(width <= 759px)' srcset='/mobile2.webp'><img src='/desktop.jpg' alt='Hero'></picture>"
        ),
        "![Hero](/desktop.jpg)"
    );
}

#[test]
fn pending_table_header_flushes_before_intervening_sections_and_empty_blocks() {
    let separated_by_heading = md(
        "<div><table><thead><tr><th>A</th><th>B</th></tr></thead></table></div>\
         <h2>Next Section</h2>\
         <div><table><tbody><tr><td>1</td><td>2</td></tr></tbody></table></div>",
    );
    assert_eq!(
        separated_by_heading,
        "| A | B |\n| --- | --- |\n\n## Next Section\n\n|  |  |\n| --- | --- |\n| 1 | 2 |"
    );

    let separated_by_empty_quote = md(
        "<div><table><thead><tr><th>K</th><th>V</th></tr></thead></table></div>\
         <blockquote></blockquote>\
         <div><table><tbody><tr><td>x</td><td>y</td></tr></tbody></table></div>",
    );
    assert_eq!(
        separated_by_empty_quote,
        "| K | V |\n| --- | --- |\n\n|  |  |\n| --- | --- |\n| x | y |"
    );

    let separated_by_empty_pre = md(
        "<div><table><thead><tr><th>Col1</th><th>Col2</th></tr></thead></table></div>\
         <pre>   </pre>\
         <div><table><tbody><tr><td>left</td><td>right</td></tr></tbody></table></div>",
    );
    assert_eq!(
        separated_by_empty_pre,
        "| Col1 | Col2 |\n| --- | --- |\n\n|  |  |\n| --- | --- |\n| left | right |"
    );
}

#[test]
fn html5_block_card_links_stay_single_link_with_br_separators() {
    let card = md("<a href='https://ex.test/show/1'>\
            <div>12</div>\
            <div><img src='https://ex.test/poster.webp' alt='Poster'></div>\
            <h3>The Voice</h3>\
            <p>A <strong>great</strong> show.</p>\
            <div><img src='https://ex.test/play.svg' alt=''></div>\
         </a>\
         <a href='https://ex.test/show/2' title='Second'>\
            <div>Second Show</div>\
            <p>More details</p>\
         </a>");
    assert_eq!(
        card,
        "[12<br>![Poster](https://ex.test/poster.webp)<br>The Voice<br>A **great** show.<br>![](https://ex.test/play.svg)](https://ex.test/show/1)\n\n\
         [Second Show<br>More details](https://ex.test/show/2 \"Second\")"
    );

    // CommonMark §4.2 + §6.5: heading-led `<a>` wrappers (both standalone and
    // multi-block cards) preserve ATX heading syntax instead of flattening.
    assert_eq!(
        md("<a href='/post'><div><h2>Standalone Heading</h2></div></a>"),
        "## [Standalone Heading](/post)"
    );
    assert_eq!(
        md("<a href='https://ex.test/ext/1'>\
                <h3><img src='https://ex.test/icon.png' alt='Ext'> Extension Title</h3>\
                <p>ext_key / by Author</p>\
                <p>v2.0.0 • 09 Dec 2026</p>\
            </a>"),
        "### [![Ext](https://ex.test/icon.png) Extension Title](https://ex.test/ext/1)\n\n\
         [ext\\_key / by Author](https://ex.test/ext/1)\n\n\
         [v2.0.0 • 09 Dec 2026](https://ex.test/ext/1)"
    );

    // Inline phrasing links remain untouched.
    assert_eq!(
        md("<p><a href='/inline'><b>Bold</b> and <i>Italic</i></a></p>"),
        "[**Bold** and *Italic*](/inline)"
    );

    // Complex nested block structures (lists/tables) inside `<a>` do not flatten into `<br>`.
    let with_list = md("<a href='/list'><ul><li>One</li><li>Two</li></ul></a>");
    assert!(
        with_list.contains("- [One](/list)") && with_list.contains("- [Two](/list)"),
        "list inside <a> must preserve list structure: {with_list}"
    );
}

#[test]
fn round33_split_text_heading_and_aria_hidden_carousel_link_fallback() {
    assert_eq!(
        md("<h1 aria-label='Software still starts  with you'>\
                <span aria-hidden='true'>Sof</span>\
                <span aria-hidden='true'>twa</span>\
                <span aria-hidden='true'>re</span>\
            </h1>"),
        "# Software still starts with you"
    );
    // Heading with real non-aria-hidden text preserves authored children.
    assert_eq!(
        md("<h2 aria-label='Custom Label'><span aria-hidden='true'>★</span> Visible Title</h2>"),
        "## ★ Visible Title"
    );
    // Non-aria-hidden `<a href>` inside an `aria-hidden="true"` carousel slide
    // falls back to its own `aria-label` instead of emitting `[](url)`.
    assert_eq!(
        md("<div class='slide' aria-hidden='true'>\
                <a href='https://shop.test/item/1' aria-label='Camera Film'></a>\
                <a href='https://shop.test/item/2' aria-hidden='true' aria-label='SelfHidden'></a>\
                <button aria-label='IgnoredBtn'></button>\
            </div>"),
        "[Camera Film](https://shop.test/item/1) [](https://shop.test/item/2)"
    );
}

#[test]
fn link_title_escapes_html_angle_brackets_per_commonmark() {
    let out = md(
        "<a href='https://ex.test/c/1' title='fix inline `<script>` &amp; <b>tags</b>'>commit</a>",
    );
    assert_eq!(
        out,
        "[commit](https://ex.test/c/1 \"fix inline &#96;&lt;script&gt;&#96; & &lt;b&gt;tags&lt;/b&gt;\")"
    );
    assert!(
        !out.contains("<script>"),
        "raw <script> must never leak into Markdown link title: {out}"
    );
}

#[test]
fn single_badge_plus_labeled_image_card_link_preserves_standalone_image_link() {
    let banner = md("<a href='https://ex.test/game/1'>\
            <div>Now Available</div>\
            <div><img src='https://ex.test/banner.webp' alt='Fire Emblem: Fortune'></div>\
         </a>");
    assert_eq!(
        banner,
        "[Now Available](https://ex.test/game/1)\n\n[![Fire Emblem: Fortune](https://ex.test/banner.webp)](https://ex.test/game/1)"
    );
}

#[test]
fn leading_images_hoist_out_of_block_card_links_and_decorative_data_images_omit() {
    // 1. Block card link starting with a thumbnail image (`<br>` separator) hoists
    //    the image above a clean, non-nested CommonMark `[...](href)` link.
    let event_card = md("<ul><li><a href='https://tickets.test/event/1'>\
            <div><img src='https://cdn.test/show.webp' alt=''></div>\
            <div>Tuesday, Dec 8 at 9:00 PM</div>\
            <div>Frequency Of Love Tour</div>\
            <div>YouTube Theater, Inglewood, CA</div>\
        </a></li></ul>");
    assert_eq!(
        event_card,
        "- ![](https://cdn.test/show.webp)\n\n  [Tuesday, Dec 8 at 9:00 PM<br>Frequency Of Love Tour<br>YouTube Theater, Inglewood, CA](https://tickets.test/event/1)"
    );

    // 2. Block card link starting with an inline icon image followed by space + text
    //    blocks hoists the labeled icon without breaking the outer link.
    let ext_card = md("<a href='https://ext.test/extension/json'>\
            <div><img src='https://ext.test/icon.svg' alt='JSON Editor'> JSON Editor</div>\
            <div>bw_jsoneditor / by Author</div>\
            <div>v2.2.0 • 08 Dec 2026</div>\
        </a>");
    assert_eq!(
        ext_card,
        "![JSON Editor](https://ext.test/icon.svg)\n\n[JSON Editor<br>bw\\_jsoneditor / by Author<br>v2.2.0 • 08 Dec 2026](https://ext.test/extension/json)"
    );

    // 3. Standalone image-only link stays wrapped as `[![Alt](img)](href)`.
    assert_eq!(
        md("<a href='https://ex.test/logo'><img src='https://ex.test/logo.png' alt='Logo'></a>"),
        "[![Logo](https://ex.test/logo.png)](https://ex.test/logo)"
    );

    // 4. HTML5 §4.8.4.4.4: purely decorative standalone empty-alt `data:image/`
    //    icons/spacers are omitted, while labeled `data:image/` images, remote
    //    images, and lazy-load `data:image/` placeholders inside `<a href>` stay
    //    (so `<a href><img src="data:image/gif;..."></a>` never becomes `[](url)`).
    let data_imgs = md("<div>\
            <p>Movie Title</p>\
            <img src=\"data:image/svg+xml,%3csvg%20width='16'%3e%3c/svg%3e\" alt=''>\
            <img src='data:image/gif;base64,R0lGODlhAQABAAAAACw='>\
            <p>Comedy Action</p>\
            <img src='data:image/png;base64,AAAA' alt='Rating Badge'> \
            <img src='https://cdn.test/poster.jpg' alt=''>\
            <p><a href='https://video.test/v/1'><img src='data:image/gif;base64,R0lGODlhAQABAAAAACw=' alt=''></a></p>\
        </div>");
    assert_eq!(
        data_imgs,
        "Movie Title\n\nComedy Action\n\n![Rating Badge](data:image/png;base64,AAAA) ![](https://cdn.test/poster.jpg)\n\n[![](data:image/gif;base64,R0lGODlhAQABAAAAACw=)](https://video.test/v/1)"
    );
}

#[test]
fn mathml_namespaced_math_annotations_and_tex_images_emit_latex() {
    // 1. KaTeX / MathML <annotation encoding="application/x-tex"> with aria-hidden duplicate.
    let katex = md(
        "<p>Point is <span class='katex'><span class='katex-mathml'><math><semantics><mrow><mn>1</mn><mi>/</mi><mn>72</mn></mrow><annotation encoding='application/x-tex'>1/72</annotation></semantics></math></span><span class='katex-html' aria-hidden='true'>1/72</span></span> inch.</p>",
    );
    assert_eq!(katex, "Point is $1/72$ inch.");

    // 2. Presentation MathML without annotation converts to LaTeX (fractions, scripts, symbols).
    let mml = md(
        "<p><math><mfrac><mrow><mtext>d</mtext><mi>Q</mi></mrow><mrow><mtext>d</mtext><mi>θ</mi></mrow></mfrac><mo>=</mo><msub><mi>C</mi><mi>p</mi></msub></math></p>",
    );
    assert_eq!(mml, r"$\frac{\text{d}Q}{\text{d}\theta}={C}_{p}$");

    // 3. XML-namespaced <mml:math> and <m:math> elements convert cleanly.
    let prefixed = md(
        "<p><mml:math><mml:mover accent='true'><mml:mi>X</mml:mi><mml:mo>¯</mml:mo></mml:mover></mml:math> and <m:math><m:msup><m:mn>2</m:mn><m:mn>8</m:mn></m:msup></m:math></p>",
    );
    assert_eq!(prefixed, r"$\overline{X}$ and ${2}^{8}$");

    // 4. Display MathML emits $$...$$.
    let display = md("<math display='block'><msqrt><mi>x</mi><mo>+</mo><mn>1</mn></msqrt></math>");
    assert_eq!(display, r"$$\sqrt{x+1}$$");

    // 5. Explicit LaTeX renderer images (CodeCogs, WordPress, mimeTeX, MediaWiki).
    let imgs = md(
        "<p><img src='https://latex.codecogs.com/gif.latex?W%20%5Cto%20e%20%5Cnu_e'> \
         <img class='latex' alt='f: S^n \\rightarrow R^n' src='https://s0.wp.com/latex.php?latex=f'> \
         <img src='https://math.example/cgi-bin/mimetex.cgi?a+b=c'> \
         <img class='mwe-math-fallback-image-display' alt='E=mc^2' src='/math.svg'></p>",
    );
    assert_eq!(
        imgs,
        r"$W \to e \nu_e$ $f: S^n \rightarrow R^n$ $a+b=c$ $$E=mc^2$$"
    );
}

#[test]
fn author_tex_spans_preserve_text_percent_adjacent_inline_and_bare_environments() {
    // `%` inside `\text{...}` is literal text, not a TeX comment.
    let pct = md(r"<p>$$\begin{array}{c}\text{Bo4%} & 83.11\end{array}$$</p>");
    assert_eq!(pct, r"$$\begin{array}{c}\text{Bo4%} & 83.11\end{array}$$");

    // Adjacent inline spans `$a$$b$` close cleanly without misparsing `$$`.
    let adj = md(r"<p>$a+b$$c+d$</p>");
    assert_eq!(adj, "$a+b$<!-- -->$c+d$");

    // Bare top-level `\begin{align}...\end{align}` wraps as display math.
    let bare = md("<p>\\begin{align}\nx &= 1 \\\\\ny &= 2\n\\end{align}</p>");
    assert_eq!(bare, r"$$\begin{align} x &= 1 \\ y &= 2 \end{align}$$");

    // Ordinary bracketed citations and balanced URL parens never emit `\[...\]` or `\(...\)`.
    let cite = md("<p>See [1] and <a href='https://ex.test/paper_(2005)'>ref</a>.</p>");
    assert_eq!(cite, "See \\[1] and [ref](https://ex.test/paper_(2005)).");
    assert!(!cite.contains("\\]"));
    assert!(!cite.contains("\\("));
}

#[test]
fn tables_preserve_rowspan_html_clean_cells_and_flatten_trivial_layout_boxes() {
    // Non-empty rowspan > 1 preserves structure via clean HTML fallback without <colgroup>/<p>/<b> bloat.
    let spanned = md("<table><colgroup><col><col></colgroup><tbody>\
         <tr><td rowspan='2'><p><b>Group</b></p></td><td><p>A</p></td></tr>\
         <tr><td><p>B</p></td></tr>\
         </tbody></table>");
    assert!(
        spanned.contains("<table>")
            && spanned.contains("<td rowspan=\"2\">Group</td>")
            && !spanned.contains("<colgroup>")
            && !spanned.contains("<p>")
            && !spanned.contains("<b>"),
        "spanned table should emit clean semantic HTML: {spanned}"
    );

    // Empty rowspan/colspan placeholder cells do not force HTML fallback.
    let empty_span = md("<table><tbody>\
         <tr><th colspan='2' rowspan='3'><img src='' alt=''></th></tr>\
         <tr><th>Key</th><td>Val</td></tr>\
         <tr><th>K2</th><td>V2</td></tr>\
         </tbody></table>");
    assert!(
        !empty_span.contains("<table>") && empty_span.contains("| Key | Val |"),
        "empty rowspan placeholder must not force HTML fallback: {empty_span}"
    );

    // Multi-line GFM cells collapse blank lines to spaces instead of injecting `<br><br>`.
    let multiline = md("<table><thead><tr><th>Day</th><th>Event</th></tr></thead>\
         <tbody><tr><td><p>Sunday</p><p>11:00 am</p></td><td>Worship</td></tr></tbody></table>");
    assert_eq!(
        multiline,
        "| Day | Event |\n| --- | --- |\n| Sunday 11:00 am | Worship |"
    );

    // Trivial headless image-only and short 1x1 layout boxes flatten to plain blocks.
    let layout = md(
        "<table><tr><td><img src='/spacer.gif' alt=''></td><td><img src='/b.gif' alt='Ad'></td></tr></table>\
         <table><tr><td>Recherche</td></tr></table>\
         <table><tr><td>&nbsp;</td></tr></table>",
    );
    assert!(
        !layout.contains("| --- |")
            && layout.contains("Recherche")
            && layout.contains("![Ad](/b.gif)"),
        "trivial layout boxes must flatten without pipe table syntax: {layout}"
    );

    // Closed WAI-ARIA dialog (`role="dialog" aria-hidden="true"`) is suppressed.
    let modal = md(
        "<p>Visible article.</p><div role='dialog' aria-hidden='true'><p>Hidden modal</p></div>",
    );
    assert_eq!(modal, "Visible article.");
}

#[test]
fn html_fallback_preserves_multiline_transcript_and_br_breaks_in_prose_cells() {
    // Multi-paragraph prose/transcript cells inside HTML fallback tables must
    // preserve `<br>` speaker breaks and place `<p>` paragraphs on separate
    // lines without introducing blank lines (`\n\n`) that terminate a
    // CommonMark Type 6 HTML block.
    let transcript = md("<table><tbody>\
        <tr><td colspan='2'>Header</td></tr>\
        <tr><td>\
            <table><tr><td>Nav</td></tr></table>\
            <p>CNN BREAKING NEWS</p>\
            <p>Subhead</p>\
            <p>Aired August 27, 2011</p>\
            <p>RUSH TRANSCRIPT</p>\
            <p><br>     ANCHOR A: First line.<br> <br>     ANCHOR B: Second line.<br> <br>     ANCHOR A: Third line.</p>\
        </td></tr>\
    </tbody></table>");
    assert!(
        transcript.contains("ANCHOR A: First line.<br>\n<br>\nANCHOR B: Second line.<br>\n<br>\nANCHOR A: Third line."),
        "speaker line breaks inside multi-paragraph cell must survive HTML fallback:\n{transcript}"
    );
    assert!(
        transcript.contains("\n<p>CNN BREAKING NEWS</p>\n<p>Subhead</p>"),
        "retained <p> elements inside prose cells should sit on separate lines:\n{transcript}"
    );
    assert!(
        !transcript.contains("\n\n"),
        "HTML fallback table must not contain blank lines that split the CommonMark HTML block:\n{transcript}"
    );

    // Zero-<p> cells with >= 4 <br> breaks (forum posts, logs) also preserve <br>\n.
    let br_only = md("<table><tbody>\
        <tr><td rowspan='2'>Post</td><td>Line 1<br>Line 2<br>Line 3<br>Line 4<br>Line 5</td></tr>\
        <tr><td>Reply</td></tr>\
    </tbody></table>");
    assert!(
        br_only.contains("Line 1<br>\nLine 2<br>\nLine 3<br>\nLine 4<br>\nLine 5"),
        "multi-break zero-<p> cell must preserve <br> newlines:\n{br_only}"
    );

    // Compact data-table cells with 1-3 <br> breaks keep collapsing to spaces.
    let compact = md("<table><tbody>\
        <tr><td rowspan='2'>Alice<br>CEO</td><td>Q1</td></tr>\
        <tr><td>Q2</td></tr>\
    </tbody></table>");
    assert!(
        compact.contains("<td rowspan=\"2\">Alice CEO</td>") && !compact.contains("<br>"),
        "compact data-table cell with 1 <br> should stay clean single-line:\n{compact}"
    );
}

#[test]
fn aligned_table_chunks_keep_headers_and_cited_urls() {
    let rows: String = (1..=80)
        .map(|n| {
            format!(
                "<tr><td><a href='https://example.com/endpoint-{n}'>endpoint-{n}</a></td><td>region-{}</td><td>{} per minute</td></tr>",
                n % 5,
                100 + n
            )
        })
        .collect();
    let markdown = md(&format!(
        "<h2>Limits</h2><table><thead><tr><th align='left'>Endpoint</th><th align='center'>Region</th><th align='right'>Rate limit</th></tr></thead><tbody>{rows}</tbody></table>"
    ));
    let head = "| Endpoint | Region | Rate limit |\n| :--- | :---: | ---: |\n";
    assert!(markdown.contains(head), "{markdown}");

    let chunks = chunk_cited_markdown(&fold_reference_links(&markdown), 2000);
    assert!(chunks.len() > 1, "table must be split");
    for chunk in &chunks {
        assert!(
            chunk.text.contains(head),
            "chunk {} has no table header:\n{}",
            chunk.index,
            chunk.text
        );
    }
    for n in 1..=80 {
        let row = format!(
            "| [endpoint-{n}][{n}] | region-{} | {} per minute |",
            n % 5,
            100 + n
        );
        let url = format!("[{n}]: https://example.com/endpoint-{n}");
        let holders: Vec<_> = chunks
            .iter()
            .filter(|chunk| chunk.text.lines().any(|line| line == row))
            .collect();
        assert_eq!(holders.len(), 1, "row {n} must be whole in one chunk");
        assert!(
            holders[0].text.lines().any(|line| line == url),
            "chunk {} cites [{n}] without its URL",
            holders[0].index
        );
    }
}
