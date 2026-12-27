//! Purely structural (class-name free) content-density main-content selection
//! and boilerplate pruning over any [`Dom`].
//!
//! Uses only HTML5/WAI-ARIA element semantics, DOM topology, text/link/control
//! ratios, and prose density — zero CSS class/ID blocklists and zero site
//! rules.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use crate::main_content_prune::{
    is_chrome_landmark, is_pure_tex_macro_preamble, is_semantic_data_table,
    is_unambiguous_ad_or_tracker, prune_dense_boilerplate,
};
use crate::{Dom, NodeKind};

pub(crate) const MAX_BOILERPLATE_DEPTH: usize = 1024;
pub(crate) const MAX_BOILERPLATE_NODES: usize = 250_000;

pub(crate) const LINK_DENSE_PERCENT: usize = 40;
pub(crate) const LINK_DENSE_HIGH_PERCENT: usize = 65;
pub(crate) const LINK_DENSE_MAX_FREE_CHARS: usize = 600;
const MAIN_MIN_CHARS: usize = 80;

#[derive(Clone, Copy, Default)]
pub(crate) struct Stats {
    pub(crate) text: usize,
    pub(crate) link: usize,
    pub(crate) cjk_free: usize,
    pub(crate) prose: usize,
    pub(crate) punct: usize,
    pub(crate) p_blocks: usize,
    pub(crate) links: usize,
    pub(crate) controls: usize,
    pub(crate) images: usize,
    pub(crate) linked_images: usize,
    pub(crate) empty_links: usize,
    pub(crate) tags: usize,
    pub(crate) code_chars: usize,
    pub(crate) data_table_free: usize,
    pub(crate) has_h1: bool,
    pub(crate) has_heading: bool,
    pub(crate) has_linked_heading: bool,
    pub(crate) has_textarea: bool,
    pub(crate) has_article: bool,
    pub(crate) code: bool,
    pub(crate) math: bool,
    pub(crate) data_table: bool,
}

impl Stats {
    pub(crate) fn free(self) -> usize {
        self.text.saturating_sub(self.link)
    }

    /// Semantic non-link text length giving CJK/Hangul/Kana ideographs 2.5×
    /// weight for dominant-container selection and short-article retention
    /// (while keeping `prune_dense_boilerplate` thresholds calibrated on raw
    /// character counts).
    pub(crate) fn weighted_free(self) -> usize {
        self.free()
            .saturating_add(self.cjk_free.saturating_mul(3) / 2)
    }

    /// Link weight including image-only links (`<a><img></a>`) and icon-only
    /// links (`<a><svg/></a>`) which carry zero text chars yet form thumbnail
    /// grids, carousels, and share toolbars.
    pub(crate) fn effective_link_weight(self) -> (usize, usize) {
        let bonus = self
            .linked_images
            .saturating_mul(24)
            .saturating_add(self.empty_links.saturating_mul(24));
        (
            self.text.saturating_add(bonus),
            self.link.saturating_add(bonus),
        )
    }

    /// Composite prose/content mass used to distinguish real document content
    /// from navigation, sidebars, widgets, and chrome.
    pub(crate) fn content_mass(self) -> usize {
        let free = self.weighted_free();
        let math_bonus = if self.math { 200 } else { 0 };
        self.prose
            .saturating_add(self.cjk_free.saturating_mul(3) / 2)
            .saturating_add(self.punct.saturating_mul(12))
            .saturating_add(self.code_chars)
            .saturating_add(self.data_table_free)
            .saturating_add(math_bonus)
            .saturating_add(free / 3)
    }

    fn merge(&mut self, child: Self) {
        self.text = self.text.saturating_add(child.text);
        self.link = self.link.saturating_add(child.link);
        self.cjk_free = self.cjk_free.saturating_add(child.cjk_free);
        self.prose = self.prose.saturating_add(child.prose);
        self.punct = self.punct.saturating_add(child.punct);
        self.p_blocks = self.p_blocks.saturating_add(child.p_blocks);
        self.links = self.links.saturating_add(child.links);
        self.controls = self.controls.saturating_add(child.controls);
        self.images = self.images.saturating_add(child.images);
        self.linked_images = self.linked_images.saturating_add(child.linked_images);
        self.empty_links = self.empty_links.saturating_add(child.empty_links);
        self.tags = self.tags.saturating_add(child.tags);
        self.code_chars = self.code_chars.saturating_add(child.code_chars);
        self.data_table_free = self.data_table_free.saturating_add(child.data_table_free);
        self.has_h1 |= child.has_h1;
        self.has_heading |= child.has_heading;
        self.has_linked_heading |= child.has_linked_heading;
        self.has_textarea |= child.has_textarea;
        self.has_article |= child.has_article;
        self.code |= child.code;
        self.math |= child.math;
        self.data_table |= child.data_table;
    }
}

struct Frame<N> {
    node: N,
    tag: &'static str,
    in_link: bool,
    in_article: bool,
    in_code: bool,
    kids: std::vec::IntoIter<N>,
    stats: Stats,
}

pub(crate) fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{3040}'..='\u{30FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{2FA1F}'
    )
}

/// Semantic character length with 2.5× weight for CJK/Hangul/Kana ideographs
/// (each ideograph carries roughly 2.5× the information density of a Latin
/// character, preventing short CJK articles from triggering full-body fallback).
pub(crate) fn weighted_char_len(text: &str) -> usize {
    let mut total = 0usize;
    let mut cjk = 0usize;
    for ch in text.chars() {
        total += 1;
        if is_cjk_char(ch) {
            cjk += 1;
        }
    }
    total
        .saturating_mul(2)
        .saturating_add(cjk.saturating_mul(3))
        / 2
}

fn count_punct_and_nonws(text: &str) -> (usize, usize, usize) {
    let mut nonws = 0usize;
    let mut cjk = 0usize;
    let mut punct = 0usize;
    for ch in text.chars() {
        if !ch.is_whitespace() {
            nonws += 1;
            if is_cjk_char(ch) {
                cjk += 1;
            }
            if matches!(
                ch,
                '.' | ',' | ';' | '?' | '!' | '。' | '，' | '、' | '！' | '？' | '；'
            ) {
                punct += 1;
            }
        }
    }
    (nonws, cjk, punct)
}

fn contains_tex_math(text: &str) -> bool {
    if text.contains("\\(")
        || text.contains("\\[")
        || text.contains("$$")
        || text.contains("\\frac")
        || text.contains("\\dfrac")
        || text.contains("\\newcommand")
        || text.contains("\\begin{")
    {
        return true;
    }
    // Inline `$...$` TeX spans (require a TeX operator `\`, `^`, or `_` inside
    // paired `$` delimiters so ordinary prices like `$50 ... $200` never match).
    let mut rest = text;
    while let Some(open) = rest.find('$') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('$') else {
            break;
        };
        let inner = &rest[..close];
        if !inner.is_empty()
            && inner.len() <= 200
            && !inner.starts_with(char::is_whitespace)
            && !inner.ends_with(char::is_whitespace)
            && (inner.contains('\\') || inner.contains('^') || inner.contains('_'))
        {
            return true;
        }
        rest = &rest[close + 1..];
    }
    false
}

fn canonical_tag(tag: &str) -> &'static str {
    match tag {
        "p" => "p",
        "blockquote" => "blockquote",
        "li" => "li",
        "dd" => "dd",
        "figcaption" => "figcaption",
        "div" => "div",
        "section" => "section",
        "article" => "article",
        "main" => "main",
        "table" => "table",
        "tr" => "tr",
        "td" => "td",
        "th" => "th",
        "thead" => "thead",
        "tbody" => "tbody",
        "ul" => "ul",
        "ol" => "ol",
        "dl" => "dl",
        "form" => "form",
        "span" => "span",
        "center" => "center",
        "pre" => "pre",
        "code" => "code",
        "h1" => "h1",
        "h2" => "h2",
        "h3" => "h3",
        "h4" => "h4",
        "h5" => "h5",
        "h6" => "h6",
        "a" => "a",
        _ => "",
    }
}

/// Summary returned alongside the pruned node set so `convert_main_content` can
/// tell whether pruning retained substantive prose even when huge nav/footer
/// chrome made `pruned_len / full_len` small.
#[derive(Clone, Copy, Default)]
pub(crate) struct PruneSummary {
    pub(crate) retained_free: usize,
    pub(crate) retained_mass: usize,
    pub(crate) post_chrome_mass: usize,
    pub(crate) dropped_text: usize,
    pub(crate) dropped_link: usize,
    pub(crate) dropped_legal_footer: bool,
    pub(crate) retained_has_h1: bool,
    pub(crate) retained_has_signal: bool,
}

impl PruneSummary {
    pub(crate) fn has_substantive_retention(self, pruned_weighted_len: usize) -> bool {
        if !self.retained_has_signal {
            return false;
        }
        if pruned_weighted_len >= 100 && self.retained_free >= 60 {
            // Keep pruned output when it retains a meaningful share of the
            // non-chrome prose mass (so short articles on mega-menu sites never
            // fall back to 30 KB of menus, while broken over-pruning still falls back).
            return self.post_chrome_mass == 0
                || self.retained_mass * 4 >= self.post_chrome_mass
                || self.retained_free >= 450;
        }
        // Short articles / CJK captions surrounded by heavy link-chrome menus
        // or legal footers: keep when the pruned output carries clear heading
        // or paragraph signal and discarded mass was chrome/links/footer.
        let discarded_is_chrome = (self.dropped_text >= 250
            && self.dropped_link * 100 >= self.dropped_text * 40)
            || (self.dropped_legal_footer && self.retained_has_h1);
        pruned_weighted_len >= 40
            && self.retained_free >= 20
            && discarded_is_chrome
            && (self.post_chrome_mass == 0
                || self.retained_mass * 4 >= self.post_chrome_mass
                || self.retained_free >= 120)
    }
}

/// Full structural boilerplate-pruning pass returning the set of nodes to hide.
pub(crate) fn prune_structural<D: Dom + ?Sized>(
    dom: &D,
    root: D::NodeId,
    strip_chrome: bool,
) -> HashSet<D::NodeId>
where
    D::NodeId: Hash + Eq,
{
    prune_structural_with_summary(dom, root, strip_chrome).0
}

pub(crate) fn prune_structural_with_summary<D: Dom + ?Sized>(
    dom: &D,
    root: D::NodeId,
    strip_chrome: bool,
) -> (HashSet<D::NodeId>, PruneSummary)
where
    D::NodeId: Hash + Eq,
{
    let mut pruned: HashSet<D::NodeId> = HashSet::new();
    let mut stats: HashMap<D::NodeId, Stats> = HashMap::new();
    let mut parent: HashMap<D::NodeId, D::NodeId> = HashMap::new();
    let mut mains: Vec<D::NodeId> = Vec::new();
    let mut articles: Vec<D::NodeId> = Vec::new();

    collect_stats(
        dom,
        root,
        strip_chrome,
        true,
        &mut pruned,
        &mut stats,
        &mut parent,
        &mut mains,
        &mut articles,
    );

    let root_stats = stats.get(&root).copied().unwrap_or_default();
    let landmark_root = select_landmark_root(&mains, &articles, &stats, &parent, root_stats);
    if let Some(main_id) = landmark_root {
        hide_ancestor_siblings(dom, main_id, &parent, &stats, &mut pruned);
    }

    let scope = landmark_root.unwrap_or(root);
    let scope_stats = stats.get(&scope).copied().unwrap_or_default();

    // Pass 1: prune link-dense menus/lists/carousels, link-directory tables,
    // card feeds, and control-heavy forms inside `scope`.
    let dropped_legal_footer = if scope_stats.text >= MAIN_MIN_CHARS {
        prune_dense_boilerplate(dom, scope, &stats, &mut pruned)
    } else {
        false
    };

    // Pass 2: recompute post-prune stats inside `scope`.
    let mut rem_stats: HashMap<D::NodeId, Stats> = HashMap::new();
    let mut rem_parent: HashMap<D::NodeId, D::NodeId> = HashMap::new();
    let mut unused_m = Vec::new();
    let mut unused_a = Vec::new();
    collect_stats(
        dom,
        scope,
        false,
        false,
        &mut pruned,
        &mut rem_stats,
        &mut rem_parent,
        &mut unused_m,
        &mut unused_a,
    );
    let rem_scope = rem_stats.get(&scope).copied().unwrap_or_default();

    // Isolate the dominant structural prose container ONLY when substantial
    // low-density/chrome siblings remain AND without ever discarding low-link
    // prose, code, math, or data-table siblings.
    let mut final_root = scope;
    if rem_scope.weighted_free() >= 180
        && let Some(dense_root) =
            find_dominant_content_root(dom, scope, landmark_root.is_some(), &rem_stats, &pruned)
        && dense_root != scope
    {
        hide_ancestor_siblings_in_scope(
            dom,
            dense_root,
            scope,
            &rem_parent,
            &rem_stats,
            &mut pruned,
        );
        final_root = dense_root;
    }

    let final_s = rem_stats.get(&final_root).copied().unwrap_or(rem_scope);
    let summary = PruneSummary {
        retained_free: final_s.weighted_free(),
        retained_mass: final_s.content_mass(),
        post_chrome_mass: rem_scope.content_mass(),
        dropped_text: scope_stats.text.saturating_sub(final_s.text),
        dropped_link: scope_stats.link.saturating_sub(final_s.link),
        dropped_legal_footer,
        retained_has_h1: final_s.has_h1,
        retained_has_signal: final_s.p_blocks > 0
            || final_s.has_heading
            || final_s.code
            || final_s.math
            || final_s.data_table
            || final_s.punct >= 2,
    };
    (pruned, summary)
}

#[allow(clippy::too_many_arguments)]
fn collect_stats<D: Dom + ?Sized>(
    dom: &D,
    root: D::NodeId,
    strip_chrome: bool,
    initial_pass: bool,
    pruned: &mut HashSet<D::NodeId>,
    stats: &mut HashMap<D::NodeId, Stats>,
    parent: &mut HashMap<D::NodeId, D::NodeId>,
    mains: &mut Vec<D::NodeId>,
    articles: &mut Vec<D::NodeId>,
) where
    D::NodeId: Hash + Eq,
{
    let mut stack: Vec<Frame<D::NodeId>> = vec![Frame {
        node: root,
        tag: "",
        in_link: false,
        in_article: false,
        in_code: false,
        kids: dom.children(root).collect::<Vec<_>>().into_iter(),
        stats: Stats::default(),
    }];
    let mut visited = 0usize;
    while let Some(frame) = stack.last_mut() {
        let Some(child) = frame.kids.next() else {
            let mut done = stack.pop().expect("frame");
            finalize_node_stats(dom, &mut done, pruned);
            stats.insert(done.node, done.stats);
            if let Some(up) = stack.last_mut() {
                up.stats.merge(done.stats);
            }
            continue;
        };
        if !initial_pass && pruned.contains(&child) {
            continue;
        }
        visited += 1;
        if visited > MAX_BOILERPLATE_NODES {
            continue;
        }
        let in_link = frame.in_link;
        let in_article = frame.in_article;
        let in_code = frame.in_code;
        match dom.node_kind(child) {
            NodeKind::Text(text) => {
                let (n, cjk, p) = count_punct_and_nonws(text);
                frame.stats.text = frame.stats.text.saturating_add(n);
                if in_link {
                    frame.stats.link = frame.stats.link.saturating_add(n);
                } else {
                    frame.stats.cjk_free = frame.stats.cjk_free.saturating_add(cjk);
                    frame.stats.punct = frame.stats.punct.saturating_add(p);
                }
                if in_code {
                    frame.stats.code_chars = frame.stats.code_chars.saturating_add(n);
                } else if !in_link && contains_tex_math(text) {
                    frame.stats.math = true;
                }
            }
            NodeKind::Element(tag) => {
                if matches!(
                    tag,
                    "head" | "script" | "style" | "noscript" | "noframes" | "template" | "title"
                ) {
                    continue;
                }
                if initial_pass {
                    if crate::visibility::is_hidden_aria_dialog(dom, child)
                        || (!in_code && crate::visibility::nonrendered_serialized_state(dom, child))
                        || (!in_code && is_pure_tex_macro_preamble(dom, child, tag))
                        || tag == "marquee"
                        || is_unambiguous_ad_or_tracker(dom, child, tag)
                    {
                        pruned.insert(child);
                        continue;
                    }
                    if strip_chrome && is_chrome_landmark(dom, child, tag, in_article) {
                        pruned.insert(child);
                        continue;
                    }
                    if tag == "main"
                        || dom
                            .attribute(child, "role")
                            .is_some_and(|r| r.trim().eq_ignore_ascii_case("main"))
                    {
                        mains.push(child);
                    } else if tag == "article"
                        || dom
                            .attribute(child, "role")
                            .is_some_and(|r| r.trim().eq_ignore_ascii_case("article"))
                    {
                        articles.push(child);
                    }
                }
                parent.insert(child, stack.last().expect("frame").node);
                if stack.len() >= MAX_BOILERPLATE_DEPTH {
                    continue;
                }
                let is_math_img = tag == "img" && crate::math::image_tex(dom, child).is_some();
                let mut init = Stats {
                    tags: 1,
                    links: usize::from(tag == "a"),
                    controls: usize::from(matches!(
                        tag,
                        "input" | "button" | "select" | "textarea"
                    )),
                    images: usize::from(tag == "img"),
                    linked_images: usize::from(in_link && tag == "img" && !is_math_img),
                    has_textarea: tag == "textarea",
                    has_article: tag == "article",
                    math: crate::mathml::is_math_element(tag) || is_math_img,
                    ..Stats::default()
                };
                if tag == "pre" {
                    init.code = true;
                }
                stack.push(Frame {
                    node: child,
                    tag: canonical_tag(tag),
                    in_link: in_link || tag == "a",
                    in_article: in_article || matches!(tag, "article" | "main"),
                    in_code: in_code || matches!(tag, "pre" | "code"),
                    kids: dom.children(child).collect::<Vec<_>>().into_iter(),
                    stats: init,
                });
            }
            NodeKind::Document | NodeKind::Other => {}
        }
    }
}

fn finalize_node_stats<D: Dom + ?Sized>(
    dom: &D,
    done: &mut Frame<D::NodeId>,
    pruned: &HashSet<D::NodeId>,
) where
    D::NodeId: Hash + Eq,
{
    let free = done.stats.free();
    match done.tag {
        "h1" if done.stats.text > 0 => {
            done.stats.has_h1 = true;
            done.stats.has_heading = true;
        }
        "h2" | "h3" | "h4" | "h5" | "h6" if done.stats.text > 0 => {
            if matches!(done.tag, "h2" | "h3") {
                done.stats.has_heading = true;
            }
            if done.stats.links > 0 && done.stats.link * 100 >= done.stats.text * 50 {
                done.stats.has_linked_heading = true;
            }
        }
        "code" if done.stats.text >= 8 => {
            done.stats.code = true;
        }
        "a" if done.stats.text == 0 && done.stats.images == 0 => {
            done.stats.empty_links = 1;
        }
        "p" | "blockquote" => {
            if free >= 40 && done.stats.link * 2 < done.stats.text {
                done.stats.p_blocks = done.stats.p_blocks.max(1);
                done.stats.prose = done.stats.prose.max(free);
            } else if free >= 20 && done.stats.punct >= 1 && done.stats.link * 2 < done.stats.text {
                done.stats.prose = done.stats.prose.max(free);
            }
        }
        "li" | "dd" | "figcaption" => {
            if free >= 45 && done.stats.link * 2 < done.stats.text {
                done.stats.prose = done.stats.prose.max(free);
            }
        }
        "table" if is_semantic_data_table(dom, done.node, done.stats, pruned) => {
            done.stats.data_table = true;
            done.stats.data_table_free = done.stats.data_table_free.max(free);
        }
        _ => {}
    }
}

fn is_descendant_of<N: Copy + Eq + Hash>(mut node: N, ancestor: N, parent: &HashMap<N, N>) -> bool {
    let mut steps = 0usize;
    while let Some(&p) = parent.get(&node) {
        if p == ancestor {
            return true;
        }
        node = p;
        steps += 1;
        if steps > MAX_BOILERPLATE_DEPTH {
            break;
        }
    }
    false
}

fn select_dominant_node<N: Copy + Eq + Hash>(nodes: &[N], stats: &HashMap<N, Stats>) -> Option<N> {
    if nodes.is_empty() {
        return None;
    }
    if nodes.len() == 1 {
        let id = nodes[0];
        let s = stats.get(&id).copied().unwrap_or_default();
        return (s.text >= MAIN_MIN_CHARS || (s.text >= 30 && s.content_mass() >= 60))
            .then_some(id);
    }
    let mut ranked: Vec<(N, Stats, usize)> = nodes
        .iter()
        .map(|&id| {
            let s = stats.get(&id).copied().unwrap_or_default();
            (id, s, s.content_mass())
        })
        .filter(|&(_, s, _)| s.free() >= 40)
        .collect();
    if ranked.is_empty() {
        return None;
    }
    // Prefer genuine prose/single-item landmarks over zero-paragraph thumbnail
    // card-grid landmarks (e.g. a "Recommended items" `<article>` full of
    // linked-image cards beside the actual `<article>`).
    let has_clean_landmark = ranked
        .iter()
        .any(|&(_, s, _)| s.p_blocks >= 1 || s.linked_images <= 2);
    if has_clean_landmark {
        ranked.retain(|&(_, s, _)| s.p_blocks > 0 || !(s.linked_images >= 4 && s.links >= 8));
    }
    if ranked.is_empty() {
        return None;
    }
    ranked.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.free().cmp(&a.1.free())));
    let (best_id, best_s, best_mass) = ranked[0];
    let best_free = best_s.free();
    if ranked.len() == 1 {
        return (best_free >= MAIN_MIN_CHARS || best_mass >= 120).then_some(best_id);
    }
    let second_mass = ranked[1].2;
    let total_mass: usize = ranked.iter().map(|x| x.2).sum();
    if best_free >= 150 && best_mass * 100 >= total_mass * 65 && second_mass * 3 <= best_mass {
        Some(best_id)
    } else {
        None
    }
}

fn select_landmark_root<N: Copy + Eq + Hash>(
    mains: &[N],
    articles: &[N],
    stats: &HashMap<N, Stats>,
    parent: &HashMap<N, N>,
    root_stats: Stats,
) -> Option<N> {
    let main_pick = select_dominant_node(mains, stats);
    if let Some(main_id) = main_pick {
        let inner_articles: Vec<N> = articles
            .iter()
            .copied()
            .filter(|&a| is_descendant_of(a, main_id, parent))
            .collect();
        if let Some(art_id) = select_dominant_node(&inner_articles, stats) {
            let ms = stats.get(&main_id).copied().unwrap_or_default();
            let as_ = stats.get(&art_id).copied().unwrap_or_default();
            let outside_text = ms.text.saturating_sub(as_.text);
            let outside_link = ms.link.saturating_sub(as_.link);
            let outside_free = ms.free().saturating_sub(as_.free());
            let outside_is_link_heavy =
                outside_text >= 200 && outside_link * 100 >= outside_text * 45;
            let outside_not_low_link_prose =
                outside_free < 300 || outside_link * 100 >= outside_text * 35;
            if outside_is_link_heavy
                && outside_not_low_link_prose
                && (!ms.data_table || as_.data_table)
                && (!ms.code || as_.code)
                && (!ms.math || as_.math)
            {
                return Some(art_id);
            }
        }
        return Some(main_id);
    }

    let art_pick = select_dominant_node(articles, stats)?;
    let s = stats.get(&art_pick).copied().unwrap_or_default();
    let outside_text = root_stats.text.saturating_sub(s.text);
    let outside_link = root_stats.link.saturating_sub(s.link);
    let outside_free = root_stats.free().saturating_sub(s.free());
    let outside_p_blocks = root_stats.p_blocks.saturating_sub(s.p_blocks);
    // If there is vastly more multi-paragraph low-link prose OUTSIDE `<article>`
    // (e.g. a small summary `<article>` above a huge multi-paragraph body), do
    // not discard the rest of the page via landmark isolation alone.
    if outside_free >= s.free().saturating_mul(3)
        && outside_p_blocks >= 3
        && outside_text > 0
        && outside_link * 100 < outside_text * 35
    {
        return None;
    }
    if s.text >= MAIN_MIN_CHARS || (s.text >= 40 && s.text * 5 >= root_stats.text) {
        Some(art_pick)
    } else {
        None
    }
}

fn hide_ancestor_siblings<D: Dom + ?Sized>(
    dom: &D,
    target: D::NodeId,
    parent: &HashMap<D::NodeId, D::NodeId>,
    stats: &HashMap<D::NodeId, Stats>,
    pruned: &mut HashSet<D::NodeId>,
) where
    D::NodeId: Hash + Eq,
{
    let target_has_h1 = stats.get(&target).is_some_and(|s| s.has_h1);
    let mut keep_title_used = target_has_h1;
    let mut cur = target;
    let mut steps = 0usize;
    while let Some(&up) = parent.get(&cur) {
        steps += 1;
        if steps > MAX_BOILERPLATE_DEPTH {
            break;
        }
        let sibs: Vec<D::NodeId> = dom.children(up).collect();
        let cur_idx = sibs.iter().position(|&s| s == cur);
        let kept_h1_sib = if !keep_title_used
            && let Some(idx) = cur_idx
            && idx > 0
        {
            sibs[..idx].iter().rev().take(2).copied().find(|&sib| {
                let s = stats.get(&sib).copied().unwrap_or_default();
                s.has_h1 && s.text <= 500 && s.link * 2 <= s.text
            })
        } else {
            None
        };
        if kept_h1_sib.is_some() {
            keep_title_used = true;
        }
        for (sib_idx, sib) in sibs.iter().copied().enumerate() {
            let is_adjacent_data_table = cur_idx.is_some_and(|ci| sib_idx.abs_diff(ci) == 1)
                && stats.get(&sib).is_some_and(|s| {
                    s.data_table
                        && s.data_table_free >= 40
                        && s.text > 0
                        && s.link * 100 < s.text * 65
                });
            if sib != cur
                && Some(sib) != kept_h1_sib
                && !is_adjacent_data_table
                && !matches!(dom.node_kind(sib), NodeKind::Other | NodeKind::Document)
            {
                pruned.insert(sib);
            }
        }
        cur = up;
    }
}

fn hide_ancestor_siblings_in_scope<D: Dom + ?Sized>(
    dom: &D,
    target: D::NodeId,
    scope: D::NodeId,
    parent: &HashMap<D::NodeId, D::NodeId>,
    stats: &HashMap<D::NodeId, Stats>,
    pruned: &mut HashSet<D::NodeId>,
) where
    D::NodeId: Hash + Eq,
{
    let target_has_h1 = stats.get(&target).is_some_and(|s| s.has_h1);
    let mut keep_title_used = target_has_h1;
    let mut cur = target;
    let mut steps = 0usize;
    while cur != scope {
        let Some(&up) = parent.get(&cur) else {
            break;
        };
        steps += 1;
        if steps > MAX_BOILERPLATE_DEPTH {
            break;
        }
        let sibs: Vec<D::NodeId> = dom.children(up).collect();
        let cur_idx = sibs.iter().position(|&s| s == cur);
        let kept_h1_sib = if !keep_title_used
            && let Some(idx) = cur_idx
            && idx > 0
        {
            sibs[..idx].iter().rev().take(2).copied().find(|&sib| {
                let s = stats.get(&sib).copied().unwrap_or_default();
                s.has_h1 && s.text <= 500 && s.link * 2 <= s.text
            })
        } else {
            None
        };
        if kept_h1_sib.is_some() {
            keep_title_used = true;
        }
        for (sib_idx, sib) in sibs.iter().copied().enumerate() {
            let is_adjacent_data_table = cur_idx.is_some_and(|ci| sib_idx.abs_diff(ci) == 1)
                && stats.get(&sib).is_some_and(|s| {
                    s.data_table
                        && s.data_table_free >= 40
                        && s.text > 0
                        && s.link * 100 < s.text * 65
                });
            if sib != cur
                && Some(sib) != kept_h1_sib
                && !is_adjacent_data_table
                && !matches!(dom.node_kind(sib), NodeKind::Other | NodeKind::Document)
            {
                pruned.insert(sib);
            }
        }
        cur = up;
    }
}

/// Greedily descend from `scope` into the tightest structural container that
/// captures the page's prose/code/math/table content while shedding ONLY
/// boilerplate siblings (never dropping low-link prose, code, math, or data
/// table siblings).
fn find_dominant_content_root<D: Dom + ?Sized>(
    dom: &D,
    scope: D::NodeId,
    scope_is_landmark: bool,
    stats: &HashMap<D::NodeId, Stats>,
    pruned: &HashSet<D::NodeId>,
) -> Option<D::NodeId>
where
    D::NodeId: Hash + Eq,
{
    let scope_s = stats.get(&scope).copied().unwrap_or_default();
    let total_mass = scope_s.content_mass();
    if total_mass < 200 {
        return None;
    }
    let mut cur = scope;
    let mut best = scope;
    for _ in 0..32 {
        let cur_s = stats.get(&cur).copied().unwrap_or_default();
        let cur_mass = cur_s.content_mass();
        if cur_mass == 0 {
            break;
        }
        let mut children: Vec<(D::NodeId, &'static str, Stats, usize)> = Vec::new();
        for ch in dom.children(cur) {
            if pruned.contains(&ch) {
                continue;
            }
            let NodeKind::Element(tag) = dom.node_kind(ch) else {
                continue;
            };
            let ctag = canonical_tag(tag);
            let s = stats.get(&ch).copied().unwrap_or_default();
            if s.text == 0 {
                continue;
            }
            children.push((ch, ctag, s, s.content_mass()));
        }
        if children.is_empty() {
            break;
        }
        if children.len() == 1 {
            let (only, ctag, s, _) = children[0];
            if matches!(
                ctag,
                "div" | "section" | "main" | "article" | "form" | "center"
            ) && s.free() * 100 >= cur_s.free() * 90
            {
                cur = only;
                continue;
            }
            break;
        }
        children.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| b.2.free().cmp(&a.2.free())));
        let (top_id, top_tag, top_s, top_mass) = children[0];
        if !matches!(
            top_tag,
            "div" | "section" | "main" | "article" | "td" | "form" | "center"
        ) {
            break;
        }

        // Combined metrics of ALL siblings that would be dropped at this level.
        let outside_text = cur_s.text.saturating_sub(top_s.text);
        let outside_link = cur_s.link.saturating_sub(top_s.link);
        let outside_free = cur_s.free().saturating_sub(top_s.free());
        let outside_prose = cur_s.prose.saturating_sub(top_s.prose);
        let outside_p_blocks = cur_s.p_blocks.saturating_sub(top_s.p_blocks);
        let outside_code = cur_s.code_chars.saturating_sub(top_s.code_chars);
        let outside_table = cur_s.data_table_free.saturating_sub(top_s.data_table_free);
        let drops_math = cur_s.math && !top_s.math;
        let drops_table = cur_s.data_table && !top_s.data_table;
        let drops_prose_article = cur_s.has_article
            && !top_s.has_article
            && outside_free >= 100
            && outside_text > 0
            && outside_link * 100 < outside_text * 25;

        // Hard safety walls: NEVER descend past code, math, semantic data tables,
        // a vastly larger directory/index sibling, or a substantive low-link
        // `<article>` sibling.
        if outside_code > 0
            || drops_math
            || drops_table
            || drops_prose_article
            || outside_table >= 20
            || (outside_text >= 20_000 && top_s.text.saturating_mul(20) < outside_text)
        {
            break;
        }
        // Must retain a commanding share of overall scope prose mass.
        if top_mass * 100 < total_mass * 65 || top_s.weighted_free() < 140 {
            break;
        }
        // Check whether the combined dropped siblings look like real low-link
        // document prose rather than chrome/sidebar/footer/widgets.
        let outside_is_low_link = outside_text > 0 && outside_link * 100 < outside_text * 32;
        let outside_has_real_prose = outside_is_low_link
            && (outside_p_blocks >= 2
                || outside_prose >= 180
                || (outside_free >= 180 && outside_free * 5 >= top_s.free()));
        if outside_has_real_prose {
            break;
        }
        // Inside an explicit `<main>` / `<article>`, only shed siblings that
        // clearly look like link/control/image chrome (not short metadata/bios).
        let dropped_links = cur_s.links.saturating_sub(top_s.links);
        let dropped_images = cur_s.images.saturating_sub(top_s.images);
        let dropped_controls = cur_s.controls.saturating_sub(top_s.controls);
        if scope_is_landmark {
            let outside_is_chrome = (outside_text >= 200
                && outside_link * 100 >= outside_text * 35)
                || dropped_links >= 12
                || dropped_controls >= 5
                || (outside_p_blocks == 0
                    && outside_prose.saturating_mul(4) < top_s.prose
                    && outside_text > 0
                    && outside_link * 100 >= outside_text * 25
                    && (dropped_links >= 6 || dropped_images >= 4));
            if !outside_is_chrome {
                break;
            }
        }
        if outside_text >= 60 || dropped_links >= 4 || dropped_images >= 3 || dropped_controls >= 3
        {
            best = top_id;
        }
        cur = top_id;
    }
    (best != scope).then_some(best)
}

#[cfg(test)]
mod tests {
    use diting_dom::{DomReadView, NodeData, NodeId, parse_html};

    use crate::{Converter, Dom, NodeKind, Options, convert_main_content};

    struct TestDom<'a> {
        view: &'a DomReadView<'a>,
    }

    impl Dom for TestDom<'_> {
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
    }

    fn main_md(html: &str) -> String {
        let dom = parse_html(html);
        let view = dom.read_view();
        let adapter = TestDom { view: &view };
        let conv = Converter::new(Options {
            hoist_fences: true,
            ..Options::default()
        });
        convert_main_content(&conv, &adapter, view.document())
    }

    #[test]
    fn suppresses_serialized_json_and_escaped_html_while_keeping_code_json() {
        let big_json = format!(
            r#"{{"id":1,"title":"Widget","handle":"widget","vendor":"Acme","price":"{}","sku":"SKU-1"}}"#,
            "x".repeat(520)
        );
        let truncated_json = format!(
            r#"{{"id":2,"title":"Trunc","handle":"trunc","vendor":"Acme","sku":"S2","desc":"{}"#,
            "y".repeat(520)
        );
        let escaped_dump = format!(
            "{}</body></html>",
            "&lt;div class=&quot;card&quot;&gt;noise&lt;/div&gt;".repeat(45)
        );
        let prose = "Real article prose describing the product in detail. ".repeat(10);
        let html = format!(
            "<!doctype html><html><body><main>\
             <h1>Widget Review</h1>\
             <p>{prose}</p>\
             <div class='hydrated'>{big_json}</div>\
             <div class='hydrated-trunc'>{truncated_json}</div>\
             <div class='broken'>{escaped_dump}</div>\
             <pre><code>{big_json}</code></pre>\
             </main></body></html>"
        );
        let md = main_md(&html);
        assert!(md.contains("Widget Review"), "{md}");
        assert!(md.contains("Real article prose"), "{md}");
        // Only the `<pre><code>` JSON block survives, not the unhidden non-code divs.
        assert_eq!(md.matches("\"handle\":\"widget\"").count(), 1, "{md}");
        assert!(!md.contains("\"handle\":\"trunc\""), "{md}");
        assert!(!md.contains("</html>"), "{md}");
    }

    #[test]
    fn suppresses_noframes_dropdowns_chrome_iframes_and_textarea_mirror() {
        let prose = "Primary story content with meaningful sentences and punctuation. ".repeat(8);
        let opts: String = (1..=10)
            .map(|i| format!("<option value='{i}'>Country Option {i}</option>"))
            .collect();
        let html = format!(
            "<!doctype html><html><body><article>\
             <h1>Story Title</h1>\
             <p>{prose}</p>\
             <noframes><p>Legacy frameset fallback noise</p></noframes>\
             <select>{opts}</select>\
             <iframe width='24' height='24' src='https://tracker.example/btn.html'></iframe>\
             <iframe width='800' height='90' scrolling='no' src='https://cdn.example/banner.htm'></iframe>\
             <iframe width='560' height='315' allowfullscreen src='https://video.example/embed/123'></iframe>\
             <div><pre>duplicate mirror markdown</pre><textarea></textarea></div>\
             <pre><code>fn real_code() {{}}</code></pre>\
             </article></body></html>"
        );
        let md = main_md(&html);
        assert!(md.contains("Story Title"), "{md}");
        assert!(!md.contains("Legacy frameset"), "{md}");
        assert!(!md.contains("Country Option 1"), "{md}");
        assert!(!md.contains("tracker.example"), "{md}");
        assert!(!md.contains("banner.htm"), "{md}");
        assert!(md.contains("video.example/embed/123"), "{md}");
        assert!(!md.contains("duplicate mirror markdown"), "{md}");
        assert!(md.contains("fn real_code()"), "{md}");
    }

    #[test]
    fn prunes_aria_modals_share_bars_and_card_feeds_while_keeping_prose_and_ol_refs() {
        let prose = "Detailed scientific analysis of the observed phenomenon. ".repeat(10);
        let cards: String = (1..=5)
            .map(|i| {
                format!(
                    "<li><a href='/post/{i}'><img src='/thumb{i}.jpg' alt='Thumb {i}'></a>\
                     <h4><a href='/post/{i}'>Related Story {i}</a></h4><p>Short teaser {i}.</p></li>"
                )
            })
            .collect();
        let refs: String = (1..=4)
            .map(|i| {
                format!(
                    "<li><a href='/doi/{i}'><img src='/icon.png' alt=''></a> \
                     Author {i} et al. Comprehensive study of cellular mechanisms in Journal of Biology ({i}).</li>"
                )
            })
            .collect();
        let html = format!(
            "<!doctype html><html><body>\
             <div role='alertdialog'>Cookie Consent Preference Center text here.</div>\
             <div role='document'><table><tr><th>Format</th><th>Citation</th></tr><tr><td>MLA</td><td>Cite text</td></tr></table></div>\
             <div aria-hidden='true'>{}</div>\
             <article>\
               <h1>Research Paper</h1>\
               <p>{prose}</p>\
               <p><img src='/figure1.png' alt='Figure 1'></p>\
               <div><a href='https://share.example/1'></a><a href='https://share.example/2'></a></div>\
               <ul>{cards}</ul>\
               <ol>{refs}</ol>\
             </article>\
             </body></html>",
            "Offscreen modal drawer navigation content. ".repeat(4)
        );
        let md = main_md(&html);
        assert!(md.contains("Research Paper"), "{md}");
        assert!(md.contains("![Figure 1](/figure1.png)"), "{md}");
        assert!(!md.contains("Cookie Consent"), "{md}");
        assert!(!md.contains("Cite text"), "{md}");
        assert!(!md.contains("Offscreen modal"), "{md}");
        assert!(!md.contains("share.example"), "{md}");
        assert!(!md.contains("Related Story 1"), "{md}");
        assert!(
            md.contains("Comprehensive study of cellular mechanisms"),
            "{md}"
        );
    }

    #[test]
    fn prunes_chrome_tables_and_handles_pygments_and_infobox_tables() {
        let prose = "Main report body explaining the quarterly financial results. ".repeat(8);
        let html = format!(
            "<!doctype html><html><body>\
             <table><tr><td><form><input type='text' value='Search'><input type='submit' value='Go'></form></td></tr></table>\
             <table><tr><td>Location: <a href='/'>Home</a></td><td>&gt;&gt; <a href='/news'>News</a></td></tr></table>\
             <table><thead><tr><th>Extension</th><th>Status</th></tr></thead><tbody></tbody></table>\
             <h1>Quarterly Report</h1>\
             <p>{prose}</p>\
             <table><tr><td><pre>1\n2</pre></td><td><pre>let x = 1;\nlet y = 2;</pre></td></tr></table>\
             <table><tbody>\
               <tr><td colspan='2'>Header Banner</td></tr>\
               <tr><td colspan='2'>Subtitle Banner</td></tr>\
               <tr><td colspan='2'>Photo Caption</td></tr>\
               <tr><th>Metric</th><td>42</td></tr>\
             </tbody></table>\
             <p>Check $\\ne\\ $ 70 and $\\therefore\\ $ valid.</p>\
             </body></html>"
        );
        let md = main_md(&html);
        assert!(!md.contains("Search"), "search table leaked: {md}");
        assert!(!md.contains("Location:"), "breadcrumb table leaked: {md}");
        assert!(
            !md.contains("| Extension | Status |"),
            "ghost table leaked: {md}"
        );
        assert!(md.contains("let x = 1;"), "pygments code lost: {md}");
        assert!(
            md.contains("<td colspan=\"2\">Header Banner</td>"),
            "multi-colspan=2 infobox should preserve HTML table: {md}"
        );
        assert!(
            md.contains("$\\ne\\ {}$") && md.contains("$\\therefore\\ {}$"),
            "TeX control-space before closing $ must stay math: {md}"
        );
    }

    #[test]
    fn reader_tables_strip_cell_noise_preserve_direct_prose_and_promote_headerless_rows() {
        let prose =
            "Detailed analytical overview of the quarterly benchmarks and methodology. ".repeat(6);
        let html = format!(
            "<!doctype html><html><body><article>\
             <h1>Benchmark Report</h1>\
             <p>{prose}</p>\
             <table><tbody>\
               <tr><td><ul><li>depends</li></ul></td><td><ul><li>recommends</li></ul></td><td><ul><li>suggests</li></ul></td><td><ul><li>enhances</li></ul></td></tr>\
             </tbody></table>\
             <table><tbody>\
               <tr><td><a href='/a'>Alpha</a></td><td>100 units measured</td></tr>\
               <tr><td><a href='/b'>Beta</a></td><td>200 units measured</td></tr>\
             </tbody></table>\
             <table><tbody>\
               <tr><td rowspan='2'><img src='/logo.gif' alt='Logo'></td><td colspan='2'><img src='/spacer.gif' alt='Spacer'></td></tr>\
               <tr><td colspan='2'>\
                 <p>First paragraph of the transcript.</p>\
                 <p>Second paragraph of the transcript.</p>\
                 <p>Third paragraph of the transcript.</p>\
               </td></tr>\
               <tr><td colspan='2'></td></tr>\
               <tr><td></td><td><div><p>Wrapped cell <b>label</b> <a href='/x'>link</a><img src='/dot.gif' alt='phantom'> H<sub>2</sub>O</p></div></td></tr>\
             </tbody></table>\
             </article></body></html>"
        );
        let md = main_md(&html);
        // 1-row compact headerless legend strip flattens instead of producing a header-only pipe table.
        assert!(!md.contains("| - depends |"), "{md}");
        assert!(md.contains("depends") && md.contains("enhances"), "{md}");
        // Multi-row headerless pipe table promotes row 0 and unwraps links (no synthetic empty header).
        assert!(!md.contains("|  |  |"), "{md}");
        assert!(
            md.contains(
                "| Alpha | 100 units measured |\n| --- | --- |\n| Beta | 200 units measured |"
            ),
            "{md}"
        );
        // HTML fallback table drops all-empty rowspan header row, preserves colspan divider row,
        // keeps direct multi-<p> prose cells, strips <div>/<p>/<a>/<b>/<img>+alt in wrapped cells,
        // and keeps <sub>.
        assert!(!md.contains("rowspan=\"2\""), "{md}");
        assert!(
            md.contains("<p>First paragraph of the transcript.</p>"),
            "{md}"
        );
        assert!(md.contains("<tr><td colspan=\"2\"></td></tr>"), "{md}");
        assert!(
            md.contains("Wrapped cell label link H<sub>2</sub>O"),
            "{md}"
        );
        assert!(!md.contains("phantom") && !md.contains("<b>"), "{md}");
    }

    #[test]
    fn prunes_legal_footer_and_repetitive_matrix_while_keeping_cjk_short_article_and_kv_table() {
        let repeated: String = (0..24)
            .map(|i| {
                let label = if i % 2 == 0 {
                    "Feature tick active"
                } else {
                    "Image object recognition"
                };
                format!("<div>{label}</div>")
            })
            .collect();
        let html = format!(
            "<!doctype html><html><body>\
             <nav>{}</nav>\
             <div class='body'>\
               <h1>简短中文科技新闻标题</h1>\
               <p>科研团队今日发布新一代光学传感器原型，实测功耗降低三成，适用于边缘计算设备。</p>\
               <table><tbody>\
                 <tr><td>Title:</td><td><a href='/doc'>Optical Sensor Spec</a></td></tr>\
                 <tr><td>Author:</td><td><a href='/author'>Research Lab</a></td></tr>\
                 <tr><td>Date:</td><td>2026-05-01</td></tr>\
               </tbody></table>\
               <div>{repeated}</div>\
             </div>\
             <div>Copyright © 2026 Example Corp. All Rights Reserved. 京ICP备12345678号</div>\
             </body></html>",
            (1..=12)
                .map(|i| format!("<a href='/nav/{i}'>导航菜单栏目{i}</a> "))
                .collect::<String>()
        );
        let md = main_md(&html);
        assert!(md.contains("简短中文科技新闻标题"), "{md}");
        assert!(md.contains("新一代光学传感器原型"), "{md}");
        assert!(md.contains("Optical Sensor Spec"), "{md}");
        assert!(!md.contains("Image object recognition"), "{md}");
        assert!(!md.contains("京ICP备12345678号"), "{md}");
    }
}
