//! Per-rule CSS selector compilation, pseudo-element routing, and rightmost-key
//! extraction. Split out of `match_index.rs` to keep modules well below the
//! 1,500-line god-file cap (Round 19).

use std::borrow::Cow;

use diting_selectors::parser::{self, SelectorList};

use super::rule_deps::{RuleDepFlags, RuleDeps};
use super::{DitingSelector, decode_ns_selector, parse_selector, parse_selector_with_ns};
use crate::split_top_level_commas;

/// One rule's quirks-independent compiled selector state: the plain list,
/// the pseudo routing, the specificity, and 1-byte dependency flags.
/// Rightmost bucketing keys and full 9-`Vec<String>` [`RuleDeps`] are
/// transient build inputs consumed by `assemble_rule_index` and re-derived
/// from `plain`/`routing` on `remap_match_cache` (saving ~250 B inline +
/// heap buffers per rule).
#[derive(Clone)]
pub(super) struct CompiledRule {
    pub(super) plain: Option<SelectorList<DitingSelector>>,
    pub(super) routing: Option<PseudoRouting>,
    pub(super) specificity: Option<u32>,
    pub(super) dep_flags: RuleDepFlags,
}

impl CompiledRule {
    /// Visit each parsed selector list in this rule (`plain`, then `::before`,
    /// then `::after`) in canonical compilation order.
    pub(super) fn for_each_selector_list<'a>(
        &'a self,
        mut f: impl FnMut(&'a SelectorList<DitingSelector>),
    ) {
        if let Some(list) = self.plain.as_ref() {
            f(list);
        }
        if let Some(r) = self.routing.as_ref() {
            if let Some(list) = r.before.as_ref() {
                f(list);
            }
            if let Some(list) = r.after.as_ref() {
                f(list);
            }
        }
    }

    /// Visit each sub-selector's rightmost-compound bucketing key(s), unpacking
    /// `:root`, `:is(...)`, and `:where(...)` so modern utility stylesheets
    /// (Tailwind v4 / Bootstrap / Material) bucket cleanly instead of falling
    /// into the O(N·M) `unkeyed` scan.
    pub(super) fn for_each_rightmost_key<'a>(&'a self, mut f: impl FnMut(Option<RuleKey<'a>>)) {
        let mut scratch: Vec<RuleKey<'a>> = Vec::new();
        self.for_each_selector_list(|list| {
            for sel in list.slice() {
                if let Some(rk) = rightmost_key(sel) {
                    f(Some(rk));
                    continue;
                }
                scratch.clear();
                if collect_rightmost_keys(sel, &mut scratch, 0) {
                    for k in scratch.drain(..) {
                        f(Some(k));
                    }
                } else {
                    f(None);
                }
            }
        });
    }

    /// Derive full [`RuleDeps`] directly from the already-parsed selector
    /// lists (zero CSS re-parsing). Used by `remap_match_cache` when rebuilding
    /// a persisted [`super::match_index::RuleIndex`] from cached rules.
    pub(super) fn extract_deps(&self) -> RuleDeps {
        let mut deps = RuleDeps::default();
        let mut has_any_list = false;
        self.for_each_selector_list(|list| {
            has_any_list = true;
            for sel in list.slice() {
                deps.add_selector(sel);
            }
        });
        if !has_any_list {
            // Preserve the distinction between parse-invalid empty rules
            // (`RuleDepFlags::EMPTY`) and valid unboxed pseudo-only rules
            // (e.g. `::placeholder`, which carry `WILD | ZONE_UNSAFE`).
            deps.wild = self.dep_flags.wild();
            deps.zone_unsafe = self.dep_flags.zone_unsafe();
        }
        deps
    }
}

/// Per-rule pseudo-element routing after comma-list splitting: the bases
/// of the rule's `::before`/`::after` sub-selectors with their suffixes
/// stripped, kept apart from [`CompiledRule::plain`]'s sub-selectors so
/// the normal cascade never applies a pseudo base to real elements.
#[derive(Clone)]
pub(super) struct PseudoRouting {
    pub(super) before: Option<SelectorList<DitingSelector>>,
    pub(super) after: Option<SelectorList<DitingSelector>>,
}

/// The rightmost-compound key a rule selector's subject element must
/// carry, ranked by selectivity (id > class > attr > tag).
pub(super) enum RuleKey<'a> {
    Attr(Cow<'a, str>),
    Tag(&'a str),
    Class(&'a str),
    Id(&'a str),
    Root,
}

impl RuleKey<'_> {
    fn rank(&self) -> u8 {
        match self {
            RuleKey::Attr(a) if matches!(a.as_ref(), "class" | "style" | "id") => 0,
            RuleKey::Tag(_) => 1,
            RuleKey::Attr(_) => 2,
            RuleKey::Class(_) => 3,
            RuleKey::Id(_) => 4,
            RuleKey::Root => 5,
        }
    }
}

/// Normalize a stripped base selector before a trailing pseudo-element:
/// - Empty base (`::before`, `::backdrop`) -> `"*"` (CSS Selectors 4 implied universal).
/// - Base ending in whitespace or a combinator (`.a ::before`, `.a > ::after`) -> `"{base}*"`.
/// - Compound-attached base (`.a::before`) -> `base` unchanged.
fn normalize_pseudo_base(base: &str) -> String {
    let trimmed_end = base.trim_end_matches(|c: char| c.is_ascii_whitespace());
    if trimmed_end.is_empty() {
        return "*".to_string();
    }
    let had_trailing_ws = trimmed_end.len() < base.len();
    if had_trailing_ws || trimmed_end.ends_with(['>', '+', '~']) {
        format!("{base}*")
    } else {
        base.to_string()
    }
}

/// Recognize valid CSS pseudo-elements that do not generate normal/before/after
/// boxes in our layout tree (`::backdrop`, `::placeholder`, `::selection`,
/// `::marker`, `::file-selector-button`, `::-webkit-*`, `::-moz-*`, etc.),
/// returning the preceding base slice so its syntax can still be validated.
fn strip_valid_unboxed_pseudo_element(part: &str) -> Option<&str> {
    let lower = part.to_ascii_lowercase();
    for legacy in [":first-line", ":first-letter"] {
        if let Some(rest) = lower.strip_suffix(legacy)
            && !rest.ends_with(':')
        {
            return part.get(..rest.len());
        }
    }
    let dc = super::selector_pseudo::find_last_top_level_double_colon(part)?;
    let suffix = lower.get(dc + 2..)?.trim();
    if suffix.is_empty() {
        return None;
    }
    // `::before`, `::after`, `::slotted(...)`, and `::part(...)` are handled
    // by the live engine, never dropped here.
    if matches!(suffix, "before" | "after")
        || suffix.starts_with("slotted(")
        || suffix.starts_with("part(")
    {
        return None;
    }
    if let Some((base, _)) = super::selector_pseudo::split_prefixed_pseudo_element(part) {
        return Some(base);
    }
    let valid = matches!(
        suffix,
        "backdrop"
            | "placeholder"
            | "selection"
            | "target-text"
            | "spelling-error"
            | "grammar-error"
            | "marker"
            | "first-line"
            | "first-letter"
            | "file-selector-button"
            | "cue"
            | "cue-region"
            | "details-content"
            | "checkmark"
            | "picker-icon"
            | "view-transition"
    ) || ((suffix.starts_with("highlight(")
        || suffix.starts_with("view-transition-group(")
        || suffix.starts_with("view-transition-image-pair(")
        || suffix.starts_with("view-transition-old(")
        || suffix.starts_with("view-transition-new("))
        && suffix.ends_with(')'));
    valid.then(|| &part[..dc])
}

/// Wrap top-level `:host-context(<arg>)` into `:host(:host-context(<arg>))` so
/// Stylo's `Component::Host` matches featureless shadow hosts while evaluating
/// `PseudoClass::HostContext` against the host's flat-tree ancestor chain.
fn normalize_host_context(sel: &str) -> String {
    let lower = sel.to_ascii_lowercase();
    let Some(pos) = lower.find(":host-context(") else {
        return sel.to_string();
    };
    // Do not double-wrap if already inside `:host(...)`.
    if lower[..pos].ends_with(":host(") {
        return sel.to_string();
    }
    let arg_start = pos + ":host-context(".len();
    let mut depth = 1i32;
    let mut quote: Option<char> = None;
    let mut end_idx: Option<usize> = None;
    let mut iter = sel[arg_start..].char_indices();
    while let Some((off, c)) = iter.next() {
        if c == '\\' {
            let _ = iter.next();
            continue;
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    end_idx = Some(arg_start + off);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = end_idx else {
        return sel.to_string();
    };
    let mut out = String::with_capacity(sel.len() + 8);
    out.push_str(&sel[..pos]);
    out.push_str(":host(");
    out.push_str(&sel[pos..=close]);
    out.push(')');
    out.push_str(&sel[close + 1..]);
    out
}

fn empty_compiled_rule() -> CompiledRule {
    CompiledRule {
        plain: None,
        routing: None,
        specificity: None,
        dep_flags: RuleDepFlags::EMPTY,
    }
}

type ParsedRuleParts = (
    Option<SelectorList<DitingSelector>>,
    Option<PseudoRouting>,
    Option<u32>,
);

/// Parse a rule selector into `(plain, routing, specificity)` or `None` when
/// the selector is empty/invalid.
fn parse_rule_parts(selector: &str) -> Option<ParsedRuleParts> {
    let (ns_opt, selector) = decode_ns_selector(selector);
    let parse_sel = |s: &str| match ns_opt.as_ref() {
        Some(ns) => parse_selector_with_ns(s, ns),
        None => parse_selector(s),
    };
    if selector.trim().is_empty() {
        return None;
    }
    let mut plain_parts: Vec<String> = Vec::new();
    let mut before_parts: Vec<String> = Vec::new();
    let mut after_parts: Vec<String> = Vec::new();
    for part in split_top_level_commas(selector) {
        let p_raw = part.trim();
        if p_raw.is_empty() {
            // Trailing/empty comma item (`".a, "`) invalidates the whole rule.
            return None;
        }
        let p_norm = normalize_host_context(p_raw);
        let p = p_norm.as_str();
        let lower = p.to_ascii_lowercase();
        let stripped = lower
            .strip_suffix("::before")
            .map(|rest| (rest.len(), 0))
            .or_else(|| lower.strip_suffix("::after").map(|rest| (rest.len(), 1)))
            .or_else(|| {
                lower
                    .strip_suffix(":before")
                    .filter(|r| !r.ends_with(':'))
                    .map(|rest| (rest.len(), 0))
            })
            .or_else(|| {
                lower
                    .strip_suffix(":after")
                    .filter(|r| !r.ends_with(':'))
                    .map(|rest| (rest.len(), 1))
            });
        match stripped {
            Some((base_len, slot)) => {
                let base = p.get(..base_len)?;
                let norm = normalize_pseudo_base(base);
                if slot == 0 {
                    before_parts.push(norm);
                } else {
                    after_parts.push(norm);
                }
            }
            None => {
                if let Some(unboxed_base) = strip_valid_unboxed_pseudo_element(p) {
                    let norm_base = normalize_pseudo_base(unboxed_base);
                    if parse_sel(&norm_base).is_err() {
                        return None;
                    }
                    // Valid unmodeled pseudo-element (`::backdrop`,
                    // `::placeholder`, `::-webkit-*`, ...): omit this
                    // sub-selector without poisoning valid siblings.
                } else {
                    plain_parts.push(p.to_string());
                }
            }
        }
    }

    let plain = if plain_parts.is_empty() {
        None
    } else {
        Some(parse_sel(&plain_parts.join(",")).ok()?)
    };
    let before = if before_parts.is_empty() {
        None
    } else {
        Some(parse_sel(&before_parts.join(",")).ok()?)
    };
    let after = if after_parts.is_empty() {
        None
    } else {
        Some(parse_sel(&after_parts.join(",")).ok()?)
    };
    let routing = (before.is_some() || after.is_some()).then_some(PseudoRouting { before, after });

    let first_list = plain
        .as_ref()
        .or(routing.as_ref().and_then(|r| r.before.as_ref()))
        .or(routing.as_ref().and_then(|r| r.after.as_ref()));
    let specificity = first_list.and_then(|l| l.slice().first().map(|s| s.specificity()));
    Some((plain, routing, specificity))
}

/// Compile one rule selector together with its transient [`RuleDeps`] for
/// persisted incremental [`super::match_index::RuleIndex`] builds.
pub(super) fn compile_rule(selector: &str) -> (CompiledRule, RuleDeps) {
    let Some((plain, routing, specificity)) = parse_rule_parts(selector) else {
        return (empty_compiled_rule(), RuleDeps::default());
    };
    let mut rule = CompiledRule {
        plain,
        routing,
        specificity,
        dep_flags: RuleDepFlags::EMPTY,
    };
    let mut deps = RuleDeps::default();
    let mut has_any_list = false;
    rule.for_each_selector_list(|list| {
        has_any_list = true;
        for sel in list.slice() {
            deps.add_selector(sel);
        }
    });
    if !has_any_list {
        deps.wild = true;
        deps.zone_unsafe = true;
    }
    rule.dep_flags = RuleDepFlags::from_deps(&deps);
    (rule, deps)
}

/// Lightweight compilation for one-shot probe indices (`rule_match_sets` /
/// `rule_match_sets_within`) that never build or consult invalidation tables.
pub(super) fn compile_rule_for_probe(selector: &str) -> CompiledRule {
    let Some((plain, routing, specificity)) = parse_rule_parts(selector) else {
        return empty_compiled_rule();
    };
    CompiledRule {
        plain,
        routing,
        specificity,
        dep_flags: RuleDepFlags::EMPTY,
    }
}

fn ascii_lower_cow(s: &str) -> Cow<'_, str> {
    if s.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(s.to_ascii_lowercase())
    } else {
        Cow::Borrowed(s)
    }
}

/// Collect rightmost-compound keys for `selector`, recursively unpacking
/// `:root`, `:is(...)`, and `:where(...)` up to depth 2. Returns `true` only
/// when every branch of the chosen selector/functional pseudo-class is keyed.
fn collect_rightmost_keys<'a>(
    selector: &'a parser::Selector<DitingSelector>,
    out: &mut Vec<RuleKey<'a>>,
    depth: u8,
) -> bool {
    if let Some(rk) = rightmost_key(selector) {
        out.push(rk);
        return true;
    }
    let mut is_where_lists: Vec<&'a SelectorList<DitingSelector>> = Vec::new();
    for comp in selector.iter() {
        match comp {
            parser::Component::NonTSPseudoClass(super::PseudoClass::Root) => {
                out.push(RuleKey::Root);
                return true;
            }
            parser::Component::Is(list) | parser::Component::Where(list)
                if depth < 2 && !list.slice().is_empty() =>
            {
                is_where_lists.push(list);
            }
            _ => {}
        }
    }
    for list in is_where_lists {
        let mark = out.len();
        let mut all_ok = true;
        for sub in list.slice() {
            if !collect_rightmost_keys(sub, out, depth + 1) {
                all_ok = false;
                break;
            }
        }
        if all_ok && out.len() > mark {
            return true;
        }
        out.truncate(mark);
    }
    false
}

/// Extract the key from one parsed selector's rightmost compound.
pub(super) fn rightmost_key(selector: &parser::Selector<DitingSelector>) -> Option<RuleKey<'_>> {
    let mut best: Option<RuleKey<'_>> = None;
    for component in selector.iter() {
        let key = match component {
            parser::Component::ID(id) => Some(RuleKey::Id(id.0.as_str())),
            parser::Component::Class(class) => Some(RuleKey::Class(class.0.as_str())),
            parser::Component::LocalName(name) => Some(RuleKey::Tag(name.lower_name.0.as_str())),
            parser::Component::AttributeInNoNamespaceExists {
                local_name_lower, ..
            } => Some(RuleKey::Attr(Cow::Borrowed(local_name_lower.0.as_str()))),
            parser::Component::AttributeInNoNamespace { local_name, .. } => {
                Some(RuleKey::Attr(ascii_lower_cow(local_name.0.as_str())))
            }
            parser::Component::AttributeOther(attr) => Some(RuleKey::Attr(Cow::Borrowed(
                attr.local_name_lower.0.as_str(),
            ))),
            _ => None,
        };
        if let Some(key) = key
            && best.as_ref().is_none_or(|b| key.rank() > b.rank())
        {
            best = Some(key);
        }
    }
    best
}

pub(super) fn selector_has_part(selector: &parser::Selector<DitingSelector>) -> bool {
    selector
        .iter_raw_match_order()
        .any(|c| matches!(c, parser::Component::Part(_)))
}

pub(super) fn selector_has_slotted(selector: &parser::Selector<DitingSelector>) -> bool {
    selector
        .iter_raw_match_order()
        .any(|c| matches!(c, parser::Component::Slotted(_)))
}

pub(super) fn selector_crosses_shadow(selector: &parser::Selector<DitingSelector>) -> bool {
    selector.iter_raw_match_order().any(|c| {
        matches!(
            c,
            parser::Component::Host(_) | parser::Component::Slotted(_) | parser::Component::Part(_)
        )
    })
}
