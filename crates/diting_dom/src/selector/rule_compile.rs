//! Per-rule CSS selector compilation, pseudo-element routing, and rightmost-key
//! extraction. Split out of `match_index.rs` to keep modules well below the
//! 1,500-line god-file cap (Round 19).

use diting_selectors::parser::{self, SelectorList};

use super::rule_deps::RuleDeps;
use super::{parse_selector, DitingSelector};
use crate::split_top_level_commas;

/// One rule's quirks-independent compiled selector state: the plain list,
/// the pseudo routing, the specificity, each sub-selector's rightmost key
/// (`None` = keyless), and rule invalidation dependencies.
#[derive(Clone)]
pub(super) struct CompiledRule {
    pub(super) plain: Option<SelectorList<DitingSelector>>,
    pub(super) routing: Option<PseudoRouting>,
    pub(super) specificity: Option<u32>,
    pub(super) keys: Vec<Option<RuleKey>>,
    pub(super) deps: RuleDeps,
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
#[derive(Clone)]
pub(super) enum RuleKey {
    Attr(String),
    Tag(String),
    Class(String),
    Id(String),
}

impl RuleKey {
    fn rank(&self) -> u8 {
        match self {
            RuleKey::Attr(a) if matches!(a.as_str(), "class" | "style" | "id") => 0,
            RuleKey::Tag(_) => 1,
            RuleKey::Attr(_) => 2,
            RuleKey::Class(_) => 3,
            RuleKey::Id(_) => 4,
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
        if let Some(rest) = lower.strip_suffix(legacy) {
            if !rest.ends_with(':') {
                return part.get(..rest.len());
            }
        }
    }
    // Find the last top-level `::` outside quotes/brackets/parens.
    let bytes = part.as_bytes();
    let mut quote: Option<u8> = None;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut last_dc: Option<usize> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 2;
            continue;
        }
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => paren += 1,
            b')' => paren = (paren - 1).max(0),
            b'[' => bracket += 1,
            b']' => bracket = (bracket - 1).max(0),
            b':' if paren == 0 && bracket == 0 && i + 1 < bytes.len() && bytes[i + 1] == b':' => {
                last_dc = Some(i);
                i += 2;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    let dc = last_dc?;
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
    ) || ((suffix.starts_with("-webkit-") || suffix.starts_with("-moz-"))
        && suffix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        || ((suffix.starts_with("highlight(")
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
        keys: Vec::new(),
        deps: RuleDeps::default(),
    }
}

pub(super) fn compile_rule(selector: &str) -> CompiledRule {
    if selector.trim().is_empty() {
        return empty_compiled_rule();
    }
    let mut plain_parts: Vec<String> = Vec::new();
    let mut before_parts: Vec<String> = Vec::new();
    let mut after_parts: Vec<String> = Vec::new();
    for part in split_top_level_commas(selector) {
        let p_raw = part.trim();
        if p_raw.is_empty() {
            // Trailing/empty comma item (`".a, "`) invalidates the whole rule.
            return empty_compiled_rule();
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
                let Some(base) = p.get(..base_len) else {
                    return empty_compiled_rule();
                };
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
                    if parse_selector(&norm_base).is_err() {
                        return empty_compiled_rule();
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
        match parse_selector(&plain_parts.join(",")) {
            Ok(list) => Some(list),
            Err(_) => return empty_compiled_rule(),
        }
    };
    let before = if before_parts.is_empty() {
        None
    } else {
        match parse_selector(&before_parts.join(",")) {
            Ok(list) => Some(list),
            Err(_) => return empty_compiled_rule(),
        }
    };
    let after = if after_parts.is_empty() {
        None
    } else {
        match parse_selector(&after_parts.join(",")) {
            Ok(list) => Some(list),
            Err(_) => return empty_compiled_rule(),
        }
    };
    let routing = (before.is_some() || after.is_some()).then_some(PseudoRouting { before, after });

    let first_list = plain
        .as_ref()
        .or(routing.as_ref().and_then(|r| r.before.as_ref()))
        .or(routing.as_ref().and_then(|r| r.after.as_ref()));
    let specificity = first_list.and_then(|l| l.slice().first().map(|s| s.specificity()));
    let mut lists: Vec<&SelectorList<DitingSelector>> = Vec::new();
    if let Some(list) = plain.as_ref() {
        lists.push(list);
    }
    if let Some(r) = routing.as_ref() {
        if let Some(list) = r.before.as_ref() {
            lists.push(list);
        }
        if let Some(list) = r.after.as_ref() {
            lists.push(list);
        }
    }
    let keys = lists
        .iter()
        .flat_map(|list| list.slice().iter().map(rightmost_key))
        .collect();
    let mut deps = RuleDeps::default();
    if lists.is_empty() {
        deps.wild = true;
        deps.zone_unsafe = true;
    }
    for sel in lists.iter().flat_map(|l| l.slice().iter()) {
        deps.add_selector(sel);
    }
    for v in [&mut deps.classes, &mut deps.ids, &mut deps.attrs] {
        v.sort_unstable();
        v.dedup();
    }
    CompiledRule {
        specificity,
        keys,
        deps,
        plain,
        routing,
    }
}

/// Extract the key from one parsed selector's rightmost compound.
pub(super) fn rightmost_key(selector: &parser::Selector<DitingSelector>) -> Option<RuleKey> {
    let mut best: Option<RuleKey> = None;
    for component in selector.iter() {
        let key = match component {
            parser::Component::ID(id) => Some(RuleKey::Id(id.0.clone())),
            parser::Component::Class(class) => Some(RuleKey::Class(class.0.clone())),
            parser::Component::LocalName(name) => Some(RuleKey::Tag(name.lower_name.0.to_string())),
            parser::Component::AttributeInNoNamespaceExists {
                local_name_lower, ..
            } => Some(RuleKey::Attr(local_name_lower.0.to_string())),
            parser::Component::AttributeInNoNamespace { local_name, .. } => {
                Some(RuleKey::Attr(local_name.0.to_ascii_lowercase().to_string()))
            }
            parser::Component::AttributeOther(attr) => {
                Some(RuleKey::Attr(attr.local_name_lower.0.to_string()))
            }
            _ => None,
        };
        if let Some(key) = key {
            if best.as_ref().is_none_or(|b| key.rank() > b.rank()) {
                best = Some(key);
            }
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
