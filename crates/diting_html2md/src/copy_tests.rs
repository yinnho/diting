use diting_dom::{parse_html, DomReadView, NodeData, NodeId};

use crate::{output, Converter, Dom, NodeKind, Options};

struct ViewDom<'a>(&'a DomReadView<'a>);

impl Dom for ViewDom<'_> {
    type NodeId = NodeId;

    fn node_kind(&self, id: Self::NodeId) -> NodeKind<'_> {
        match &self.0.get(id).unwrap().data {
            NodeData::Document | NodeData::DocumentFragment => NodeKind::Document,
            NodeData::Element { name, .. } => NodeKind::Element(name.local.as_str()),
            NodeData::Text { contents } => NodeKind::Text(contents.as_str()),
            _ => NodeKind::Other,
        }
    }

    fn first_child(&self, id: Self::NodeId) -> Option<Self::NodeId> {
        self.0.get(id)?.first_child
    }

    fn next_sibling(&self, id: Self::NodeId) -> Option<Self::NodeId> {
        self.0.get(id)?.next_sibling
    }

    fn attribute(&self, id: Self::NodeId, name: &str) -> Option<&str> {
        self.0.get(id)?.get_attribute(name)
    }
}

#[test]
fn copy_measurement_and_iterative_drop_stay_linear() {
    let before = "x".repeat(128);
    let after = "y".repeat(128);
    let dom = parse_html(&format!(
        "{}leaf{}",
        format!("<table><tr><th>H</th></tr><tr><td>{before}").repeat(64),
        format!("{after}</td></tr></table>").repeat(64)
    ));
    let view = dom.read_view();
    let conv = Converter::new(Options {
        max_depth: usize::MAX,
        ..Options::default()
    });
    let (actual, copied) =
        output::measure_copies(|| conv.convert(&ViewDom(&view), view.document()));
    assert!(
        copied <= 2 * actual.len(),
        "copied={copied} len={}",
        actual.len()
    );

    std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(|| {
            let mut out = output::Output::from("leaf".to_owned());
            for _ in 0..20_000 {
                let mut parent = output::Output::default();
                parent.append(out);
                out = parent;
            }
            drop(out);
        })
        .expect("spawn small-stack test")
        .join()
        .expect("dropping fragments should be iterative");
}

#[test]
fn round48_wide_table_and_huge_mathml_stay_bounded() {
    let cells = r#"<td colspan="32" rowspan="64">x</td>"#.repeat(10);
    let html = format!("<table><tr>{cells}</tr></table>");
    let dom = parse_html(&html);
    let view = dom.read_view();
    let md = crate::convert(&ViewDom(&view), view.document());
    // Must degrade cleanly from pipe-table grid to linear text without OOM.
    assert!(md.contains('x') && !md.contains("| --- | --- | --- | --- | --- |"));

    // Large MathML tree must stay bounded by MAX_MATHML_NODES / MAX_MATHML_BYTES.
    let many_mi = "<mi>x</mi>".repeat(5000);
    let math_html = format!("<math><mrow>{many_mi}</mrow></math>");
    let mdom = parse_html(&math_html);
    let mview = mdom.read_view();
    let mmd = crate::convert(&ViewDom(&mview), mview.document());
    assert!(
        mmd.len() <= 70_000,
        "mathml output unbounded: {}",
        mmd.len()
    );
}
