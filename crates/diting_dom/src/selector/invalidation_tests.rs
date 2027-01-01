//! DOM-mutation invalidation: pins and the x.com-shaped bench.

use super::match_index::{LAST_SYNC_AFFECTED, LAST_SYNC_SCOPED};
use crate::tree::{Attribute, DomTree, NodeData, NodeId};
use crate::tree_sink::parse_html;
use diting_html5ever::{LocalName, Namespace, QualName, ns};

pub(super) struct Rng(pub(super) u64);
impl Rng {
    pub(super) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub(super) fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// react-native-web's shape: thousands of single-class atomic rules
/// (`.r-1abc { … }`), a `css-` base class per element, a few hundred
/// combinator/state/attribute rules on top.
fn xcom_sheet(rng: &mut Rng) -> Vec<String> {
    let mut rules = Vec::new();
    for i in 0..3200 {
        rules.push(format!(".r-{i:x}"));
    }
    for i in 0..40 {
        rules.push(format!(".css-{i}"));
    }
    for i in 0..260 {
        let a = rng.below(3200);
        let b = rng.below(3200);
        rules.push(match i % 13 {
            0 => format!(".r-{a:x}:hover"),
            1 => format!(".r-{a:x}:focus-visible"),
            2 => format!("[dir=\"rtl\"] .r-{a:x}"),
            3 => format!(".css-{} > .r-{a:x}", i % 40),
            4 => format!(".r-{a:x} .r-{b:x}"),
            5 => format!("[data-testid=\"t{}\"]", i % 50),
            6 => format!(".r-{a:x}[aria-selected=\"true\"]"),
            7 => format!("input.r-{a:x}::placeholder"),
            8 => format!(".r-{a:x}:not(.r-{b:x})"),
            9 => format!(".r-{a:x} + .r-{b:x}"),
            10 => "body".to_string(),
            11 => format!("a.r-{a:x}:visited"),
            _ => format!(".css-{}:first-child", i % 40),
        });
    }
    rules
}

fn xcom_tree(rng: &mut Rng) -> DomTree {
    fn node(rng: &mut Rng, depth: usize, count: &mut usize, out: &mut String) {
        if *count >= 2500 {
            return;
        }
        *count += 1;
        let mut class = format!("css-{}", rng.below(40));
        for _ in 0..(4 + rng.below(10)) {
            class.push_str(&format!(" r-{:x}", rng.below(3200)));
        }
        let tag = ["div", "div", "div", "span", "a", "button"][rng.below(6)];
        let testid = if rng.below(20) == 0 {
            format!(r#" data-testid="t{}""#, rng.below(50))
        } else {
            String::new()
        };
        out.push_str(&format!(r#"<{tag} class="{class}"{testid}>"#));
        if depth < 12 {
            for _ in 0..(1 + rng.below(4)) {
                node(rng, depth + 1, count, out);
            }
        } else {
            out.push_str("text");
        }
        out.push_str(&format!("</{tag}>"));
    }
    let mut body = String::new();
    let mut count = 0;
    while count < 2500 {
        node(rng, 0, &mut count, &mut body);
    }
    parse_html(&format!(
        "<!DOCTYPE html><html dir=\"ltr\"><body>{body}</body></html>"
    ))
}

fn elements(tree: &DomTree) -> Vec<NodeId> {
    tree.descendants(tree.document())
        .into_iter()
        .filter(|&n| tree.with_node(n, |x| x.is_element()).unwrap_or(false))
        .collect()
}

pub(super) fn element(tag: &str, class: &str) -> NodeData {
    NodeData::Element {
        name: QualName::new(None, ns!(html), LocalName::from(tag)),
        attrs: vec![Attribute {
            name: QualName::new(None, Namespace::default(), LocalName::from("class")),
            value: class.into(),
        }],
        template_contents: None,
        mathml_annotation_xml_integration_point: false,
        live_value: None,
        live_checked: None,
        live_indeterminate: false,
    }
}

/// One run's worth of x.com compose-page churn at a given write volume.
fn churn(tree: &DomTree, rng: &mut Rng, els: &[NodeId], writes: usize) {
    for _ in 0..writes {
        let n = els[rng.below(els.len())];
        let class = format!(
            "css-{} r-{:x} r-{:x}",
            rng.below(40),
            rng.below(3200),
            rng.below(3200)
        );
        set_attr(tree, n, "class", &class);
    }
    let n = els[rng.below(els.len())];
    match rng.below(3) {
        0 => set_attr(
            tree,
            n,
            "aria-selected",
            if rng.below(2) == 0 { "true" } else { "false" },
        ),
        1 => set_attr(tree, n, "style", &format!("width: {}px", rng.below(500))),
        _ => set_attr(tree, n, "data-testid", &format!("t{}", rng.below(50))),
    }
    if rng.below(3) == 0 {
        let parent = els[rng.below(els.len())];
        let d = tree.new_node(element("div", &format!("css-1 r-{:x}", rng.below(3200))));
        let t = tree.new_node(NodeData::Text {
            contents: "x".into(),
        });
        tree.append_child(d, t);
        tree.append_child(parent, d);
    }
}

/// Attribute write through the ops-path shape (old value read first).
pub(super) fn set_attr(tree: &DomTree, n: NodeId, name: &str, value: &str) {
    tree.set_attribute_noted(n, name, value);
}

/// x.com-shaped bench (not a gate):
/// `cargo test -p diting_dom --release --lib xcom_match_bench -- --ignored --nocapture`.
/// Two churn levels: light (3 writes/round) and x.com-realistic (30 — the
/// live compose page flips ~30 class/attr pairs per round), plus an idle leg
/// (no churn: the fixed per-sync hand-off cost). The #111 side-split zones
/// measured ~100µs idle / 170µs light / 386-410µs xcom on this rig with the
/// same seed, vs 358µs/786µs for the 88b1eacb first cut (whole-parent-zone
/// re-match, no side split) and 7.6ms cold.
#[test]
#[ignore]
fn xcom_match_bench() {
    let mut rng = Rng(0x7c0_3a11);
    let rules = xcom_sheet(&mut rng);
    let sels: Vec<&str> = rules.iter().map(String::as_str).collect();
    let tree = xcom_tree(&mut rng);
    let els = elements(&tree);
    tree.rule_match_sets_incremental(&sels, 1);
    let full = std::time::Instant::now();
    for _ in 0..5 {
        tree.rule_match_sets(&sels);
    }
    let full = full.elapsed() / 5;
    // No churn between syncs: the fixed per-sync overhead (cache hand-off,
    // hit-map clone-out), independent of any zone work.
    let mut idle = std::time::Duration::ZERO;
    for _ in 0..60 {
        let t = std::time::Instant::now();
        tree.rule_match_sets_incremental(&sels, 1);
        idle += t.elapsed();
    }
    eprintln!("[xcom-match-bench/idle] per-run={:?}", idle / 60);
    for &(tag, writes) in &[("light", 3usize), ("xcom", 30)] {
        let passes = 60u32;
        let mut total = std::time::Duration::ZERO;
        for _ in 0..passes {
            churn(&tree, &mut rng, &els, writes);
            let t = std::time::Instant::now();
            tree.rule_match_sets_incremental(&sels, 1);
            total += t.elapsed();
        }
        eprintln!(
            "[xcom-match-bench/{tag}] elements={} rules={} writes={} full={full:?} incremental per-run={:?}",
            els.len(),
            sels.len(),
            writes,
            total / passes
        );
    }
}

/// An attr-only sync must take the ZONED path (affected rules re-match
/// inside the write's parent subtree + ancestor chain, not the document),
/// and the zone must be complete: the differential fuzz pins the values,
/// this pins the path.
#[test]
fn attr_only_sync_rematches_inside_the_zone() {
    let mut pad = String::new();
    for _ in 0..200 {
        pad.push_str("<p>x</p>");
    }
    let tree = parse_html(&format!(
        r#"<!DOCTYPE html><html><body><div id="p"><section class="s1"><i class="a"></i><b class="b"></b></section></div>{pad}</body></html>"#
    ));
    let sels: Vec<&str> = vec![
        ".a",
        ".b",
        ".a + .b",
        "section:has(.b)",
        ".s1 .b",
        "#p .a",
        "p",
        ".q",
        ".r",
        ".pad-0",
        ".pad-1",
        ".pad-2",
        ".pad-3",
        ".pad-4",
        ".pad-5",
        ".pad-6",
        ".pad-7",
        ".pad-8",
    ];
    tree.rule_match_sets_incremental(&sels, 1);
    let i = tree.query_selector_all(".a").unwrap()[0];
    set_attr(&tree, i, "class", "b");
    let inc = tree.rule_match_sets_incremental(&sels, 1);
    assert_eq!(*inc, tree.rule_match_sets(&sels));
    assert!(
        LAST_SYNC_AFFECTED.with(|c| c.get()).is_some(),
        "stays incremental"
    );
    let zone = LAST_SYNC_SCOPED
        .with(|c| c.get())
        .expect("attr-only sync must be zoned");
    assert!(
        zone < 60,
        "zone covers the write's parent subtree + ancestors, not 200+ padding elements (got {zone})"
    );
    // Structural mutations zone the same way (siblings under the parent,
    // :empty on it).
    let em = tree.new_node(element("em", ""));
    tree.append_child(tree.query_selector_all("#p").unwrap()[0], em);
    let inc = tree.rule_match_sets_incremental(&sels, 1);
    assert_eq!(*inc, tree.rule_match_sets(&sels));
    assert!(
        LAST_SYNC_SCOPED.with(|c| c.get()).is_some(),
        "an insert zones at its parent like an attr write"
    );
    // State moves flip :hover compounds up and down the document's chains
    // — document-wide.
    tree.set_hovered_node(Some(tree.query_selector_all("p").unwrap()[0]));
    let inc = tree.rule_match_sets_incremental(&sels, 1);
    assert_eq!(*inc, tree.rule_match_sets(&sels));
    assert!(
        LAST_SYNC_SCOPED.with(|c| c.get()).is_none(),
        "state degrades to document-wide"
    );
}

/// Pre-fix hole: the old sibling-scope re-probe covered the parent's
/// children but not their subtrees, so inserting between `.a` and `.b`
/// left `.a + .b span` matching the span. The sheet pads with unrelated
/// rules so the affected-ratio gate keeps this sync on the incremental
/// path (2 structural rules of 3 would rebuild — legal, but this pin is
/// about pass 2).
#[test]
fn sibling_insert_reaches_descendants_of_later_siblings() {
    let mut pad = String::new();
    for _ in 0..60 {
        pad.push_str("<p>x</p>");
    }
    let tree = parse_html(&format!(
        r#"<!DOCTYPE html><html><body><div id="p"><i class="a"></i><b class="b"><span>s</span></b></div>{pad}</body></html>"#
    ));
    let sels: Vec<&str> = [".a + .b span", ".a ~ .b span", "li"]
        .into_iter()
        .chain([".pad-0", ".pad-1", ".pad-2", ".pad-3", ".pad-4"])
        .collect();
    tree.rule_match_sets_incremental(&sels, 1);
    let b = tree.query_selector_all(".b").unwrap()[0];
    let x = tree.new_node(element("em", ""));
    tree.insert_before(b, x);
    assert_eq!(
        *tree.rule_match_sets_incremental(&sels, 1),
        tree.rule_match_sets(&sels)
    );
    assert!(
        LAST_SYNC_AFFECTED.with(|c| c.get()).is_some(),
        "must stay incremental"
    );
}

/// Selector-heavy pool: every invalidation key gets readers — classes,
/// ids, attribute names (exists/value/prefix, nested in :not/:is/:has),
/// every combinator, :nth-*/:first/:last/:only/:empty/:root, relative
/// :has, :nth-child(of …), state, live control state, pseudo routing,
/// quirks case twins, a parse failure.
const POOL: &[&str] = &[
    ".a",
    ".b",
    ".c",
    "#x",
    "#y",
    "[data-k]",
    "[data-k='1']",
    "[data-k^='v']",
    "[aria-selected='true']",
    "[title]",
    "div",
    "span",
    ".a .b",
    ".a > .b",
    ".a + .b",
    ".a ~ .b",
    ".a + .b span",
    ".a ~ .b .c",
    "div:nth-child(2n+1)",
    "li:nth-of-type(2)",
    "li:last-child",
    ":first-child",
    ".c:only-child",
    "div:empty",
    "p:not(.a)",
    ":is(.a, #x) span",
    ":where(.b) > em",
    "section:has(.c)",
    "section:has(> .a) .b",
    "li:has(+ .b)",
    ":nth-child(2 of .a)",
    ".a:hover",
    ".b:hover span",
    ":focus",
    "div:focus-within",
    "input:checked",
    "input:checked + label",
    ":root .a",
    "html .b",
    "#x .a",
    "[dir=rtl] .a",
    ":dir(rtl)",
    ".A",
    "#X",
    ".a::before",
    ".b:after, .c",
    "em, strong",
    "*",
    "div >",
    ":not([data-k]) > span",
    "[style*='red'] em",
];

fn fuzz_fixture(quirks: bool) -> String {
    let mut body = String::new();
    for s in 0..6 {
        body.push_str(&format!(
            r#"<section class="{}">"#,
            ["a", "b", "", "c", "a b", ""][s]
        ));
        for i in 0..5 {
            let class = ["a", "b", "c", "a b", "", "A"][(s + i) % 6];
            body.push_str(&format!(
                r#"<div class="{class}" data-k="v{i}"><span>t</span><em>e</em><p class="a">p</p><i></i></div>"#
            ));
        }
        body.push_str(r#"<ul><li class="a">1</li><li class="b">2</li><li>3</li></ul>"#);
        body.push_str(r#"<input type="checkbox"><label>l</label><div></div></section>"#);
    }
    let doctype = if quirks { "" } else { "<!DOCTYPE html>" };
    format!(
        r#"{doctype}<html><body><div id="x">{body}</div><div id="y"><span>y</span></div></body></html>"#
    )
}

fn all_elements(tree: &DomTree) -> Vec<NodeId> {
    elements(tree)
        .into_iter()
        .filter(|&n| {
            !tree
                .with_node(n, |x| {
                    x.as_element()
                        .is_some_and(|e| matches!(&*e.local, "html" | "head" | "body"))
                })
                .unwrap_or(true)
        })
        .collect()
}

fn check_attached(tree: &DomTree, sels: &[&str], stage: &str) {
    let inc = tree.rule_match_sets_incremental(sels, 1);
    let full = tree.rule_match_sets(sels);
    assert_eq!(inc.specificity, full.specificity, "{stage}: specificity");
    let mut at = vec![false; tree.node_slot_count()];
    for d in tree.descendants(tree.document()) {
        at[d.index()] = true;
    }
    let mask = |v: Option<&Vec<(usize, u32)>>| -> Vec<(usize, u32)> {
        v.map(|v| v.iter().copied().filter(|&(i, _)| at[i]).collect())
            .unwrap_or_default()
    };
    for (ri, sel) in sels.iter().enumerate() {
        assert_eq!(
            mask(inc.hits.get(&ri)),
            mask(full.hits.get(&ri)),
            "{stage}: rule {ri} `{sel}`"
        );
        for slot in 0..2 {
            assert_eq!(
                mask(inc.pseudo_hits.get(&ri).map(|s| &s[slot])),
                mask(full.pseudo_hits.get(&ri).map(|s| &s[slot])),
                "{stage}: rule {ri} `{sel}` pseudo {slot}"
            );
        }
    }
}

/// One random mutation of every kind the stamps describe.
fn mutate(tree: &DomTree, rng: &mut Rng, parked: &mut Vec<NodeId>) -> &'static str {
    let els = all_elements(tree);
    // Remove churn can empty the fixture; nothing left to mutate.
    if els.is_empty() {
        return "gone";
    }
    let pick = |rng: &mut Rng| els[rng.below(els.len())];
    match rng.below(16) {
        0 | 1 => {
            let n = pick(rng);
            let v = ["a", "b", "c", "a b", "", "A", "b c a"][rng.below(7)];
            set_attr(tree, n, "class", v);
            "class"
        }
        2 => {
            let n = pick(rng);
            let name = ["data-k", "aria-selected", "title", "dir", "style"][rng.below(5)];
            let v = ["1", "v2", "true", "rtl", "color: red", ""][rng.below(6)];
            set_attr(tree, n, name, v);
            "attr"
        }
        3 => {
            let n = pick(rng);
            let v = ["x", "y", "X", "z"][rng.below(4)];
            set_attr(tree, n, "id", v);
            "id"
        }
        4 => {
            let n = pick(rng);
            let name = ["class", "data-k", "id", "title"][rng.below(4)];
            let old = tree
                .with_node(n, |x| x.get_attribute(name).map(str::to_string))
                .flatten();
            tree.with_node_mut(n, |x| {
                if let NodeData::Element { attrs, .. } = &mut x.data {
                    attrs.retain(|a| a.name.local.as_str() != name);
                }
            });
            tree.note_attr_change(n, name, Some(old.as_deref().unwrap_or("")), None);
            "remove-attr"
        }
        5 | 6 => {
            let tag = ["div", "span", "li", "em", "section", "input", "label", "p"][rng.below(8)];
            let class = ["a", "b", "c", "", "a b"][rng.below(5)];
            let n = tree.new_node(element(tag, class));
            if rng.below(2) == 0 {
                let t = tree.new_node(NodeData::Text {
                    contents: "n".into(),
                });
                tree.append_child(n, t);
            }
            let at = pick(rng);
            if rng.below(2) == 0 {
                tree.append_child(at, n);
            } else {
                tree.insert_before(at, n);
            }
            "insert"
        }
        7 => {
            tree.remove(pick(rng));
            "remove"
        }
        8 => {
            let n = pick(rng);
            tree.remove_child(n);
            parked.push(n);
            "detach"
        }
        9 => {
            if let Some(n) = parked.pop() {
                let at = pick(rng);
                if tree.ancestors(at).contains(&n) || at == n {
                    parked.push(n);
                } else {
                    tree.append_child(at, n);
                }
            }
            "reattach"
        }
        10 => {
            let (n, dest) = (pick(rng), pick(rng));
            if dest != n && !tree.ancestors(dest).contains(&n) {
                tree.detach(n);
                tree.append_child(dest, n);
            }
            "move"
        }
        11 => {
            // Text edits, to and from empty (:empty on the parent).
            let n = pick(rng);
            let kids = tree.children(n);
            let v = ["", "t", ""][rng.below(3)];
            for k in kids {
                tree.with_node_mut(k, |x| {
                    if let NodeData::Text { contents } = &mut x.data {
                        *contents = v.to_string();
                    }
                });
                tree.note_text_change(k);
            }
            "text"
        }
        12 => {
            let n = if rng.below(4) == 0 {
                None
            } else {
                Some(pick(rng))
            };
            tree.set_hovered_node(n);
            "hover"
        }
        13 => {
            let n = if rng.below(4) == 0 {
                None
            } else {
                Some(pick(rng))
            };
            tree.set_focused_node(n);
            "focus"
        }
        14 => {
            let inputs = tree.query_selector_all("input").unwrap_or_default();
            if !inputs.is_empty() {
                let n = inputs[rng.below(inputs.len())];
                let on = rng.below(2) == 0;
                tree.with_node_mut(n, |x| x.set_live_checked(on));
                tree.note_live_change();
            }
            "live"
        }
        _ => {
            // Same-value rewrite: nothing a selector can see changed.
            let n = pick(rng);
            let cur = tree
                .with_node(n, |x| x.get_attribute("class").map(str::to_string))
                .flatten()
                .unwrap_or_default();
            set_attr(tree, n, "class", &cur);
            "noop"
        }
    }
}

#[test]
fn scoped_invalidation_matches_cold_under_random_mutations() {
    let mut incremental = 0;
    let mut steps = 0;
    for seed in 1..=32u64 {
        let tree = parse_html(&fuzz_fixture(seed % 2 == 0));
        let mut rng = Rng(seed.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1);
        let sels: Vec<&str> = (0..30).map(|_| POOL[rng.below(POOL.len())]).collect();
        check_attached(&tree, &sels, "prime");
        let mut parked = Vec::new();
        for step in 0..80 {
            let kind = mutate(&tree, &mut rng, &mut parked);
            // Sometimes two mutations land in one sync.
            let kind2 = if rng.below(3) == 0 {
                mutate(&tree, &mut rng, &mut parked)
            } else {
                ""
            };
            check_attached(
                &tree,
                &sels,
                &format!("seed {seed} step {step} {kind} {kind2}"),
            );
            steps += 1;
            if LAST_SYNC_AFFECTED.with(|c| c.get()).is_some() {
                incremental += 1;
            }
        }
    }
    // The point: most syncs stay on the scoped path.
    assert!(
        incremental * 10 > steps * 7,
        "only {incremental}/{steps} syncs stayed incremental"
    );
}

#[test]
fn repeated_inserts_into_same_parent_stay_zone_scoped() {
    // 2,000 existing elements across unrelated containers so inserting 300
    // children into one container stays well under the 1/4 candidate gate.
    let mut html =
        String::from("<!doctype html><html><body><div id='target'></div><div id='rest'>");
    for i in 0..2000 {
        html.push_str(&format!("<span class='bg'>x{i}</span>"));
    }
    html.push_str("</div></body></html>");
    let tree = parse_html(&html);
    let sels = [
        "#target > span:first-child",
        "#target > span:last-child",
        "#rest .bg",
        ".missing .ancestor span",
    ];
    let _ = tree.rule_match_sets_incremental(&sels, 1);

    let target = tree.get_element_by_id("target").unwrap();
    // 300 > the old undeduped 256 cap; with deduped parent_zones this is 1 anchor.
    for _ in 0..300 {
        let el = tree.new_node(element("span", ""));
        tree.append_child(target, el);
    }
    let inc = tree.rule_match_sets_incremental(&sels, 1);
    let scoped = LAST_SYNC_SCOPED.with(|c| c.get());
    assert!(
        scoped.is_some(),
        "300 inserts into one parent should stay zone-scoped, not overflow parent_zones"
    );
    let cold = tree.rule_match_sets(&sels);
    assert_eq!(inc.hits, cold.hits);
}

#[test]
fn bloom_filter_agrees_with_qsa_across_shadow_quirks_and_comma_lists() {
    for doctype in ["<!doctype html>", ""] {
        let html = format!(
            "{doctype}<html><body>\
             <div id='wrap' class='Outer A' data-k='1'><section><pre><code>\
             <span class='token'>a</span><span class='token punc'>b</span>\
             </code></pre></section></div>\
             <div id='host'></div>\
             </body></html>"
        );
        let tree = parse_html(&html);
        let host = tree.get_element_by_id("host").unwrap();
        let shadow = tree
            .attach_shadow_root(host, crate::tree::ShadowRootMode::Open)
            .unwrap();
        let sdiv = tree.new_node(element("div", "Outer"));
        let sspan = tree.new_node(element("span", "token"));
        tree.append_child(shadow, sdiv);
        tree.append_child(sdiv, sspan);

        let sels = [
            "#wrap .token",
            ".outer span.token",
            "div[data-k] code > span",
            "[data-k='1']",
            "div[data-k='1']",
            "[class~='token']",
            ".nope .still-nope span",
            "div#wrap .punc, .token",
            ".Outer > span.token",
        ];
        let sets = tree.rule_match_sets(&sels);
        for (ri, sel) in sels.iter().enumerate() {
            let mut expected: Vec<usize> = tree
                .query_selector_all(sel)
                .unwrap()
                .into_iter()
                .map(|id| id.index())
                .collect();
            for root in tree.shadow_roots() {
                for id in tree.descendants(root) {
                    if tree.matches_selector(id, sel).unwrap_or(false) {
                        expected.push(id.index());
                    }
                }
            }
            expected.sort_unstable();
            expected.dedup();
            let got: Vec<usize> = sets
                .hits
                .get(&ri)
                .map(|v| v.iter().map(|&(i, _)| i).collect())
                .unwrap_or_default();
            assert_eq!(got, expected, "selector `{sel}` (doctype={doctype:?})");
        }
    }
}

#[test]
fn large_scale_dom_match_and_scoped_batch_perf() {
    // Realistic heavy component-doc topology: 12,000 deeply nested syntax-token
    // <span>s + 200 table rows + 100 scoped hosts, matched against 2,000 rules
    // (descendant span rules, scoped [data-v-*] / [data-diting-css-host] attr
    // rules, class rules, and comma lists). Verifies ancestor Bloom rejection,
    // by_attr bucketing, and deduped parent_zones stay fast and exact.
    let mut html = String::with_capacity(400_000);
    html.push_str("<!doctype html><html><body><div id='app'><main><div id='batch'></div>");
    for h in 0..100 {
        html.push_str(&format!(
            "<div class='host' data-diting-css-host='s{}' data-v-c{h}=''><pre><code>",
            h % 3
        ));
        for t in 0..120 {
            html.push_str(&format!(
                "<span class='token {}'>t{t}</span>",
                if t % 2 == 0 { "punctuation" } else { "keyword" }
            ));
        }
        html.push_str("</code></pre></div>");
    }
    html.push_str("</main></div></body></html>");
    let tree = parse_html(&html);

    let mut owned: Vec<String> = Vec::with_capacity(2000);
    for i in 0..800 {
        owned.push(format!(".t-widget-{i} .t-inner-{i} span"));
    }
    for i in 0..800 {
        owned.push(format!("[data-v-c{i}]"));
    }
    for i in 0..200 {
        owned.push(format!("[data-diting-css-host~='s{i}']"));
    }
    for i in 0..197 {
        owned.push(format!(".cls-{i}, .other-{i}"));
    }
    owned.push("#app .token.punctuation".into());
    owned.push("#batch > span:first-child".into());
    owned.push("#batch > span:last-child".into());
    let sels: Vec<&str> = owned.iter().map(String::as_str).collect();

    let t0 = std::time::Instant::now();
    let full = tree.rule_match_sets_incremental(&sels, 1);
    let full_ms = t0.elapsed().as_millis();
    assert_eq!(full.hits.get(&(sels.len() - 3)).map(Vec::len), Some(6000));
    assert_eq!(full.hits.get(&1600).map(Vec::len), Some(34)); // s0 hits 0,3,6..99 = 34 hosts

    // Insert 400 children into ONE container: must remain zone-scoped (1 parent anchor).
    let batch = tree.get_element_by_id("batch").unwrap();
    for _ in 0..400 {
        let el = tree.new_node(element("span", "token"));
        tree.append_child(batch, el);
    }
    let t1 = std::time::Instant::now();
    let inc = tree.rule_match_sets_incremental(&sels, 1);
    let inc_ms = t1.elapsed().as_millis();
    assert!(
        LAST_SYNC_SCOPED.with(|c| c.get()).is_some(),
        "400 inserts into #batch must remain zone-scoped (full={full_ms}ms, inc={inc_ms}ms)"
    );
    assert_eq!(inc.hits.get(&(sels.len() - 2)).map(Vec::len), Some(1));
    assert_eq!(inc.hits.get(&(sels.len() - 1)).map(Vec::len), Some(1));
    // Generous debug-mode ceilings that still catch O(N^2) regressions.
    assert!(
        full_ms < 5_000,
        "full match of 12k+ nodes x 2k rules regressed to {full_ms}ms"
    );
    assert!(
        inc_ms < 1_000,
        "scoped incremental sync of 400 inserts regressed to {inc_ms}ms"
    );
}

#[test]
fn defined_pseudo_class_tracks_custom_element_upgrade_and_invalidation() {
    let tree = parse_html(
        r#"<!DOCTYPE html><html><body>
            <div id="std"></div>
            <my-card id="ce"></my-card>
            <font-face id="reserved"></font-face>
        </body></html>"#,
    );
    let std_el = tree.get_element_by_id("std").unwrap();
    let ce_el = tree.get_element_by_id("ce").unwrap();
    let res_el = tree.get_element_by_id("reserved").unwrap();

    assert_eq!(
        tree.query_selector_all(":not(:defined)").unwrap(),
        vec![ce_el]
    );
    assert!(
        tree.query_selector_all(":defined")
            .unwrap()
            .contains(&std_el)
    );
    assert!(
        tree.query_selector_all(":defined")
            .unwrap()
            .contains(&res_el)
    );

    let sels = vec![":defined", ":not(:defined)", "my-card:defined"];
    let initial = tree.rule_match_sets_incremental(&sels, 1);
    assert!(
        initial
            .hits
            .get(&1)
            .is_some_and(|r| r.iter().any(|&(ni, _)| ni == ce_el.index()))
    );
    assert!(
        !initial
            .hits
            .get(&0)
            .is_some_and(|r| r.iter().any(|&(ni, _)| ni == ce_el.index()))
    );

    tree.set_custom_element_defined(ce_el, true);
    let after = tree.rule_match_sets_incremental(&sels, 1);
    assert_eq!(*after, tree.rule_match_sets(&sels));
    assert!(
        tree.query_selector_all(":not(:defined)")
            .unwrap()
            .is_empty()
    );
    assert!(
        after
            .hits
            .get(&2)
            .is_some_and(|r| r.iter().any(|&(ni, _)| ni == ce_el.index()))
    );
}

#[test]
fn focus_within_cleared_on_detach_and_reparent_after_blur() {
    let html = r#"<!doctype html><html id="html"><body id="body"><div id="test">
        <div id="container1"><div id="sibling2"><input id="target1"></div></div>
        <div id="container2"><div id="sibling5"><textarea id="target2"></textarea></div></div>
    </div></body></html>"#;
    let tree = parse_html(html);
    let sels = ["*", ":focus-within"];
    let html_id = tree.get_element_by_id("html").unwrap();
    let body_id = tree.get_element_by_id("body").unwrap();
    let test_id = tree.get_element_by_id("test").unwrap();
    let c1 = tree.get_element_by_id("container1").unwrap();
    let c2 = tree.get_element_by_id("container2").unwrap();
    let s2 = tree.get_element_by_id("sibling2").unwrap();
    let t1 = tree.get_element_by_id("target1").unwrap();

    // Prime cache, then focus target1.
    let _ = tree.rule_match_sets_incremental(&sels, 1);
    tree.set_focused_node(Some(t1));
    let inc_foc = tree.rule_match_sets_incremental(&sels, 1);
    assert_eq!(*inc_foc, tree.rule_match_sets(&sels));
    let fw = inc_foc.hits.get(&1).expect(":focus-within hits");
    for anc in [html_id, body_id, test_id, c1, s2, t1] {
        assert!(fw.iter().any(|&(slot, _)| slot == anc.index()));
    }

    // 1. Blur then detach `container1` in the same sync window (exact DOM
    //    `removeChild` sequence): former ancestors `html`/`body`/`test` must
    //    all drop `:focus-within`.
    tree.set_focused_node(None);
    tree.remove_child(c1);
    let inc_det = tree.rule_match_sets_incremental(&sels, 1);
    assert_eq!(*inc_det, tree.rule_match_sets(&sels));
    assert!(
        inc_det.hits.get(&1).is_none_or(Vec::is_empty),
        "detaching container1 after blur must clear :focus-within on former ancestors"
    );

    // 2. Reattach `container1` under `container2`, focus `target1`, then blur
    //    and reparent `target1` directly into `container2` (exact DOM
    //    `container2.appendChild(target1)` sequence): `container1` and
    //    `sibling2` must both drop `:focus-within`.
    tree.append_child(c2, c1);
    tree.set_focused_node(Some(t1));
    let _ = tree.rule_match_sets_incremental(&sels, 1);

    tree.set_focused_node(None);
    tree.append_child(c2, t1);
    let inc_move = tree.rule_match_sets_incremental(&sels, 1);
    assert_eq!(*inc_move, tree.rule_match_sets(&sels));
    assert!(
        inc_move.hits.get(&1).is_none_or(Vec::is_empty),
        "reparenting target1 into container2 after blur must clear :focus-within on container1/sibling2"
    );
}
