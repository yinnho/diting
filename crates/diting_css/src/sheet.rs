//! Stylesheet parse: rules, at-rules, and `@container`.
//!
//! The public parse entry points and container types stay re-exported
//! from the crate root. This module names the media, layer, nesting, and
//! keyframe helpers a stylesheet walk calls.

use std::sync::Arc;

use crate::animation::parse_keyframes_body;
use crate::layers;
use crate::media::{media_query_applies_with, parse_px};
use crate::nesting;
use crate::parsed_decl::{ParsedDecl, ParsedDeclBlock, parse_declaration_block};
use crate::props;
use crate::scope;
use crate::supports_cond::supports_condition_applies;
use crate::{CssMediaType, KeyframesMap, MediaOverrides};

/// One flattened stylesheet rule: selector text plus its declaration block.
/// Selectors are compiled lazily by the cascade via diting_dom; declarations
/// are pre-parsed once at rule construction so cascade hot loops never
/// re-tokenize `declarations` per element.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct ParsedRule {
    pub selector: String,
    pub declarations: String,
    /// `@layer` the rule was written in (0 = unlayered); see `layers`.
    pub layer: u32,
    /// Absolute URL of the declaring stylesheet (when known), used for
    /// resolving relative `<url>` / `<image>` custom properties and images.
    pub base_url: Option<Arc<str>>,
    parsed: Arc<ParsedDeclBlock>,
}

impl ParsedRule {
    /// Construct a `ParsedRule` and pre-parse its declaration block once.
    pub fn new(selector: String, declarations: String, layer: u32) -> Self {
        let parsed = Arc::new(parse_declaration_block(&declarations));
        Self {
            selector,
            declarations,
            layer,
            base_url: None,
            parsed,
        }
    }

    /// Clone this rule with a replacement declaration block (re-parsing once).
    pub fn with_declarations(&self, declarations: String) -> Self {
        let mut r = Self::new(self.selector.clone(), declarations, self.layer);
        r.base_url = self.base_url.clone();
        r
    }

    /// Pre-parsed declarations in source order.
    #[inline]
    pub fn parsed_decls(&self) -> &[ParsedDecl] {
        self.parsed.decls()
    }

    /// True ONLY when this rule declares at least one `--*` custom property
    /// (never triggered merely by values referencing `var(--token)`).
    #[inline]
    pub fn has_custom_prop_decl(&self) -> bool {
        self.parsed.has_custom_prop_decl()
    }

    /// True when at least one declaration value references `var(`.
    #[inline]
    pub fn has_var_ref(&self) -> bool {
        self.parsed.has_var_ref()
    }

    /// 64-bit Bloom bitmask of custom properties referenced via `var(...)` in
    /// this rule's declarations (`0` when no `var(` is referenced).
    #[inline]
    pub fn var_ref_mask(&self) -> u64 {
        self.parsed.var_ref_mask()
    }

    /// True when at least one declaration carries `!important`.
    #[inline]
    pub fn has_important(&self) -> bool {
        self.parsed.has_any_important()
    }

    /// True when at least one declaration targets `animation` / `animation-*`.
    #[inline]
    pub fn has_animation_decl(&self) -> bool {
        self.parsed.has_animation_decl()
    }

    /// True when at least one declaration targets `transition` / `transition-*`.
    #[inline]
    pub fn has_transition_decl(&self) -> bool {
        self.parsed.has_transition_decl()
    }

    #[inline]
    pub(crate) fn decl_block(&self) -> &ParsedDeclBlock {
        &self.parsed
    }
}

/// Attribute names referenced by attribute selectors in a rule pool
/// (`[tabindex]`, `[data-x="1"]`, `[lang|=en]`), lowercased. Feeds the
/// layout-cache invalidation decision for attribute writes: a write to a
/// layout-inert attribute is only safe to skip when no rule selects on it
/// (obscura#983).
pub fn collect_selector_attr_names(rules: &[ParsedRule]) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    for rule in rules {
        let s = rule.selector.as_bytes();
        let mut i = 0;
        while i < s.len() {
            let Some(open) = s[i..].iter().position(|&b| b == b'[').map(|p| p + i) else {
                break;
            };
            let mut j = open + 1;
            while j < s.len() && (s[j].is_ascii_alphanumeric() || s[j] == b'-' || s[j] == b'_') {
                j += 1;
            }
            // A `|` right after the ident followed by another ident is a
            // namespace prefix, not the attribute name — skip conservatively.
            // `|=` is the dash-match operator and keeps the name.
            let namespaced = s.get(j) == Some(&b'|') && s.get(j + 1) != Some(&b'=');
            if j > open + 1 && !namespaced {
                out.insert(String::from_utf8_lossy(&s[open + 1..j]).to_ascii_lowercase());
            }
            i = j.max(open + 1);
        }
    }
    out
}

/// `container-type` — marks an element as a queryable container ancestor
/// (css-conditional-5). v1 is a marker only: no size containment behavior
/// is modeled, the property just feeds `@container` target lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContainerType {
    #[default]
    Normal,
    Size,
    InlineSize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerAxis {
    Width,
    Height,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ContainerCmp {
    Ge,
    Le,
    Gt,
    Lt,
    Eq,
}

/// One size feature of a `@container` condition, value pre-resolved to px
/// (same px-only limitation as `@media` features here).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContainerFeature {
    pub axis: ContainerAxis,
    pub cmp: ContainerCmp,
    pub px: f32,
}

/// AND-combination of size features. An absent condition (bare
/// `@container name {}`) matches any qualifying container.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContainerCondition(pub Vec<ContainerFeature>);

impl ContainerCondition {
    pub fn matches(&self, width: f32, height: f32) -> bool {
        self.0.iter().all(|f| {
            let v = match f.axis {
                ContainerAxis::Width => width,
                ContainerAxis::Height => height,
            };
            match f.cmp {
                ContainerCmp::Ge => v >= f.px,
                ContainerCmp::Le => v <= f.px,
                ContainerCmp::Gt => v > f.px,
                ContainerCmp::Lt => v < f.px,
                ContainerCmp::Eq => (v - f.px).abs() < f32::EPSILON,
            }
        })
    }
}

/// One `@container` rule kept unflattened: the condition answers against the
/// element's nearest qualifying container ancestor, which only exists after
/// a layout pass — so unlike `@media` this cannot resolve at parse time
/// (moli#282: conditions that parse but never match).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContainerRule {
    pub name: Option<String>,
    pub condition: Option<ContainerCondition>,
    pub rules: Vec<ParsedRule>,
}

/// Parse a stylesheet into flattened rules. Handles nested braces, comments,
/// and the at-rules whose bodies contain ordinary rules (`@media`,
/// `@supports`, `@layer`). Other at-rules (`@font-face`, `@import`, ...)
/// are dropped: they contribute no layout-relevant rule here. `@keyframes`
/// blocks are dropped as rules but their stops land in the animation table
/// when parsed via [`parse_stylesheet_timed`].
///
/// Error recovery mirrors browsers (and upstream): an unbalanced stray `}`
/// at top level resynchronizes instead of scrambling every following rule.
pub fn parse_stylesheet_for(
    css: &str,
    viewport: (f32, f32),
    media_type: CssMediaType,
) -> Vec<ParsedRule> {
    parse_stylesheet_timed(css, viewport, media_type).0
}

/// Full stylesheet parse: flattened rules PLUS the `@keyframes` table the
/// animation sampler samples from. Rules-only callers keep
/// [`parse_stylesheet_for`]; this is the entry the layout run uses so a
/// declarative SVG's `<style>` keyframes reach style resolution.
pub fn parse_stylesheet_timed(
    css: &str,
    viewport: (f32, f32),
    media_type: CssMediaType,
) -> (Vec<ParsedRule>, KeyframesMap) {
    parse_stylesheet_timed_with(css, viewport, media_type, &MediaOverrides::default())
}

/// [`parse_stylesheet_timed`] with emulated media in play: the layout run
/// passes the page's `Emulation.setEmulatedMedia` state so `@media
/// (prefers-*)` arms follow what `matchMedia` already answers (#29).
pub fn parse_stylesheet_timed_with(
    css: &str,
    viewport: (f32, f32),
    media_type: CssMediaType,
    overrides: &MediaOverrides,
) -> (Vec<ParsedRule>, KeyframesMap) {
    props::reset_for_parse();
    layers::reset();
    let (mut rules, keyframes) = parse_stylesheet_with_containers(
        css,
        viewport,
        media_type,
        overrides,
        &mut Vec::new(),
        true,
        0,
    );
    for r in &mut rules {
        r.layer = layers::finalize_rank(r.layer);
    }
    (rules, keyframes)
}

/// [`parse_stylesheet_timed_with`] plus the `@container` table. Container
/// rules never flatten into the ordinary rule list — their conditions need
/// per-element layout answers — so callers that can evaluate them (the
/// layout run) take this entry; everyone else keeps dropping them.
pub fn parse_stylesheet_full(
    css: &str,
    viewport: (f32, f32),
    media_type: CssMediaType,
    overrides: &MediaOverrides,
) -> (Vec<ParsedRule>, KeyframesMap, Vec<ContainerRule>) {
    let mut containers = Vec::new();
    props::reset_for_parse();
    layers::reset();
    let (mut rules, keyframes) = parse_stylesheet_with_containers(
        css,
        viewport,
        media_type,
        overrides,
        &mut containers,
        true,
        0,
    );
    for r in &mut rules {
        r.layer = layers::finalize_rank(r.layer);
    }
    for c in &mut containers {
        for r in &mut c.rules {
            r.layer = layers::finalize_rank(r.layer);
        }
    }
    (rules, keyframes, containers)
}

/// Multi-stylesheet variant of [`parse_stylesheet_full`] that preserves
/// cross-sheet `@layer` and `@property` ordering while stamping each piece's
/// declaring `base_url` onto its emitted [`ParsedRule`]s.
pub fn parse_stylesheet_pieces(
    pieces: &[(&str, Option<&str>)],
    viewport: (f32, f32),
    media_type: CssMediaType,
    overrides: &MediaOverrides,
) -> (Vec<ParsedRule>, KeyframesMap, Vec<ContainerRule>) {
    let mut all_rules = Vec::new();
    let mut all_kf = KeyframesMap::new();
    let mut all_containers = Vec::new();
    props::reset_for_parse();
    layers::reset();
    for &(css, base_url) in pieces {
        if css.trim().is_empty() {
            continue;
        }
        let base_arc: Option<Arc<str>> = base_url.filter(|s| !s.is_empty()).map(Arc::from);
        let c_start = all_containers.len();
        let (mut rules, kf) = parse_stylesheet_with_containers(
            css,
            viewport,
            media_type,
            overrides,
            &mut all_containers,
            true,
            0,
        );
        if let Some(ref b) = base_arc {
            for r in &mut rules {
                r.base_url = Some(b.clone());
            }
            for c in &mut all_containers[c_start..] {
                for r in &mut c.rules {
                    r.base_url = Some(b.clone());
                }
            }
        }
        all_rules.extend(rules);
        all_kf.extend(kf);
    }
    for r in &mut all_rules {
        r.layer = layers::finalize_rank(r.layer);
    }
    for c in &mut all_containers {
        for r in &mut c.rules {
            r.layer = layers::finalize_rank(r.layer);
        }
    }
    (all_rules, all_kf, all_containers)
}

/// Parse a single stylesheet piece like [`parse_stylesheet_pieces`] with one
/// element, additionally returning its [`layers::LayerPieceData`] so multiple
/// independently cached pieces can be merged with exact CSS Cascade 5 `@layer`
/// ordering via [`layers::LayerMerger`] or [`layers::merge_layer_pieces`].
///
/// Returned [`ParsedRule::layer`] fields are already finalized for standalone
/// use (valid without remapping when at most one piece in the document uses
/// `@layer`). When combining two or more layered pieces, apply the merged
/// remap via [`layers::LayerPieceData::apply_remap`].
pub fn parse_stylesheet_piece_with_layers(
    css: &str,
    base_url: Option<&str>,
    viewport: (f32, f32),
    media_type: CssMediaType,
    overrides: &MediaOverrides,
) -> (
    Vec<ParsedRule>,
    KeyframesMap,
    Vec<ContainerRule>,
    layers::LayerPieceData,
) {
    let mut containers = Vec::new();
    props::reset_for_parse();
    layers::reset();
    if css.trim().is_empty() {
        return (
            Vec::new(),
            KeyframesMap::new(),
            containers,
            layers::LayerPieceData::default(),
        );
    }
    let base_arc: Option<Arc<str>> = base_url.filter(|s| !s.is_empty()).map(Arc::from);
    let (mut rules, keyframes) = parse_stylesheet_with_containers(
        css,
        viewport,
        media_type,
        overrides,
        &mut containers,
        true,
        0,
    );
    if let Some(ref b) = base_arc {
        for r in &mut rules {
            r.base_url = Some(b.clone());
        }
        for c in &mut containers {
            for r in &mut c.rules {
                r.base_url = Some(b.clone());
            }
        }
    }
    let layer_data = layers::LayerPieceData::capture_and_finalize(&mut rules, &mut containers);
    (rules, keyframes, containers, layer_data)
}

/// `@media`-style nesting consumes one native stack frame per level here; a
/// hostile sheet with thousands of nested group rules would otherwise blow
/// the v8-page thread stack (the globo.com 2026-11-23 crash was the sibling
/// fixed point in the flatten reparse). Real sheets nest a handful of
/// levels; deeper than this the inner rules are dropped.
const MAX_PARSE_DEPTH: usize = 96;

fn parse_stylesheet_with_containers(
    css: &str,
    viewport: (f32, f32),
    media_type: CssMediaType,
    overrides: &MediaOverrides,
    containers: &mut Vec<ContainerRule>,
    allow_flatten: bool,
    depth: usize,
) -> (Vec<ParsedRule>, KeyframesMap) {
    let mut rules = Vec::new();
    let mut keyframes = KeyframesMap::new();
    let mut ns_default: Option<String> = None;
    let mut ns_prefixes: Vec<(String, String)> = Vec::new();
    let mut current_selector = String::new();
    let mut current_decls = String::new();
    let mut block_depth = 0usize;
    let mut delim_stack: Vec<u8> = Vec::new();
    let mut in_comment = false;
    let mut in_quote: Option<char> = None;
    let mut chars = css.chars().peekable();

    while let Some(c) = chars.next() {
        if in_comment {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_comment = false;
                // CSS Syntax 3 §4.3.2: comments act as token separators, so
                // stripping `/*...*/` inside selector text must not glue
                // adjacent tokens (e.g. `[foo=bar/**/i]` -> `[foo=bar i]`).
                if block_depth == 0
                    && current_selector
                        .chars()
                        .last()
                        .is_some_and(|p| !p.is_ascii_whitespace())
                    && chars.peek().is_some_and(|n| !n.is_ascii_whitespace())
                {
                    current_selector.push(' ');
                }
            }
            continue;
        }
        if let Some(q) = in_quote {
            let dst = if block_depth > 0 {
                &mut current_decls
            } else {
                &mut current_selector
            };
            dst.push(c);
            if c == '\\' {
                if let Some(escaped) = chars.next() {
                    dst.push(escaped);
                }
            } else if c == q {
                in_quote = None;
            }
            continue;
        }
        if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            in_comment = true;
            continue;
        }
        if c == '\\' {
            let dst = if block_depth > 0 {
                &mut current_decls
            } else {
                &mut current_selector
            };
            dst.push(c);
            if let Some(escaped) = chars.next() {
                dst.push(escaped);
            }
            continue;
        }
        if c == '"' || c == '\'' {
            in_quote = Some(c);
            if block_depth > 0 {
                current_decls.push(c);
            } else {
                current_selector.push(c);
            }
            continue;
        }

        if c == '{' {
            if block_depth != 0 {
                current_decls.push(c);
            }
            block_depth += 1;
            delim_stack.push(b'{');
        } else if block_depth > 0 && (c == '(' || c == '[') {
            delim_stack.push(c as u8);
            current_decls.push(c);
        } else if block_depth > 0 && c == ')' {
            if delim_stack.last() == Some(&b'(') {
                delim_stack.pop();
            }
            current_decls.push(c);
        } else if block_depth > 0 && c == ']' {
            if delim_stack.last() == Some(&b'[') {
                delim_stack.pop();
            }
            current_decls.push(c);
        } else if c == '}' && block_depth == 0 {
            // Stray top-level close brace: error-recover and keep parsing.
            current_selector.clear();
        } else if c == '}' && delim_stack.last() != Some(&b'{') {
            // CSS Syntax 3 §5.4.8: an unmatched `}` inside `(...)` or `[...]`
            // (e.g. `--test: (});`) is a component token, NOT the closer of the
            // enclosing `{...}` rule block.
            current_decls.push(c);
        } else if c == '}' {
            delim_stack.pop();
            block_depth -= 1;
            if block_depth == 0 {
                delim_stack.clear();
                let sel = current_selector.trim();
                let decls = current_decls.trim();
                if let Some(at) = sel.strip_prefix('@') {
                    flush_at_rule(
                        at,
                        decls,
                        &mut rules,
                        &mut keyframes,
                        viewport,
                        media_type,
                        overrides,
                        containers,
                        depth,
                    );
                } else if let Some(flat) =
                    // Custom-property values legitimately hold braces, and
                    // flatten re-emits them (`--a{b}` stays `--a{b};`), so the
                    // flattened text can still contain `{`. Re-parsing that
                    // output WITH flatten re-enabled is a fixed point: same
                    // input out as in, one native frame per cycle, 32MB stack
                    // gone (globo.com, 2026-11-23). The reparse therefore runs
                    // with flatten disabled — the braces land as literal
                    // declaration text, which is their real meaning.
                    (allow_flatten
                        && depth < MAX_PARSE_DEPTH
                        && crate::has_top_level_unquoted_brace(decls))
                    .then(|| nesting::flatten(sel, decls))
                    .flatten()
                {
                    let (r, k) = parse_stylesheet_with_containers(
                        &flat,
                        viewport,
                        media_type,
                        overrides,
                        containers,
                        false,
                        depth + 1,
                    );
                    rules.extend(r);
                    keyframes.extend(k);
                } else {
                    let encoded_sel =
                        if depth == 0 && (ns_default.is_some() || !ns_prefixes.is_empty()) {
                            diting_dom::selector::encode_ns_selector(
                                sel,
                                ns_default.as_deref(),
                                &ns_prefixes,
                            )
                        } else {
                            sel.to_string()
                        };
                    rules.push(ParsedRule::new(
                        encoded_sel,
                        decls.to_string(),
                        layers::current(),
                    ));
                }
                current_selector.clear();
                current_decls.clear();
            } else {
                current_decls.push(c);
            }
        } else if c == ';' && block_depth == 0 {
            // Statement at-rules (`@layer a;`, `@namespace ...;`).
            let trimmed = current_selector.trim();
            if let Some(at) = trimmed.strip_prefix('@') {
                if let Some(p) = at_rule_prelude(at, "layer") {
                    layers::declare_list(p);
                } else if depth == 0
                    && let Some(p) = at_rule_prelude(at, "namespace")
                    && let Some((pfx, uri)) = parse_sheet_namespace(p)
                {
                    if pfx.is_empty() {
                        ns_default = Some(uri);
                    } else {
                        ns_prefixes.push((pfx, uri));
                    }
                }
            }
            current_selector.clear();
        } else if block_depth > 0 {
            current_decls.push(c);
        } else {
            current_selector.push(c);
        }
    }
    // CSS Syntax 3 §5.4.8: EOF implicitly closes any open style rule block.
    if block_depth > 0 {
        let sel = current_selector.trim();
        let decls = current_decls.trim();
        if !sel.is_empty() && !sel.starts_with('@') && !decls.is_empty() {
            let encoded_sel = if depth == 0 && (ns_default.is_some() || !ns_prefixes.is_empty()) {
                diting_dom::selector::encode_ns_selector(sel, ns_default.as_deref(), &ns_prefixes)
            } else {
                sel.to_string()
            };
            rules.push(ParsedRule::new(
                encoded_sel,
                decls.to_string(),
                layers::current(),
            ));
        }
    }
    (rules, keyframes)
}

fn parse_sheet_namespace(prelude: &str) -> Option<(String, String)> {
    let trimmed = prelude.trim();
    if trimmed.is_empty() {
        return None;
    }
    let starts_url = trimmed.starts_with('"')
        || trimmed.starts_with('\'')
        || (trimmed.len() >= 4 && trimmed.as_bytes()[..4].eq_ignore_ascii_case(b"url("));
    let (prefix, tail) = if starts_url {
        (String::new(), trimmed)
    } else {
        let mut end = 0usize;
        let bytes = trimmed.as_bytes();
        let mut unesc = String::new();
        while end < bytes.len() {
            if bytes[end] == b'\\' && end + 1 < bytes.len() {
                let ch = trimmed[end + 1..].chars().next()?;
                unesc.push(ch);
                end += 1 + ch.len_utf8();
                continue;
            }
            let ch = trimmed[end..].chars().next()?;
            if ch.is_whitespace() {
                break;
            }
            unesc.push(ch);
            end += ch.len_utf8();
        }
        if unesc.is_empty() {
            return None;
        }
        (unesc, trimmed[end..].trim_start())
    };
    let uri = if let Some(rest) = tail
        .strip_prefix("url(")
        .or_else(|| tail.strip_prefix("URL("))
    {
        let inner = rest.strip_suffix(')')?.trim();
        inner
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(inner)
            .to_string()
    } else if let Some(s) = tail.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        s.to_string()
    } else {
        tail.strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))?
            .to_string()
    };
    Some((prefix, uri))
}

/// Handle the at-rules whose bodies contain ordinary rules. `@media` applies
/// inner rules when the query holds; `@supports` when the condition evaluates
/// true; `@layer` recurses with the named layer tracked (ordering only — we
/// have no layer-priority cascade yet, so layers flatten). `@keyframes`
/// parses its stops into the animation table.
#[allow(clippy::too_many_arguments)]
fn flush_at_rule(
    at: &str,
    inner: &str,
    rules: &mut Vec<ParsedRule>,
    keyframes: &mut KeyframesMap,
    viewport: (f32, f32),
    media_type: CssMediaType,
    overrides: &MediaOverrides,
    containers: &mut Vec<ContainerRule>,
    depth: usize,
) {
    let recurse = |rules: &mut Vec<ParsedRule>,
                   keyframes: &mut KeyframesMap,
                   containers: &mut Vec<ContainerRule>| {
        if depth >= MAX_PARSE_DEPTH {
            let _ = std::io::Write::write_fmt(
                &mut std::io::stderr(),
                format_args!(
                    "diting: css nesting over {MAX_PARSE_DEPTH} deep - inner rules dropped\n"
                ),
            );
            return;
        }
        // Nested @container inside @media/@supports/@layer must surface in
        // the caller's container table, not a throwaway vec (the failing
        // branch simply never recurses — drop semantics hold there).
        let (inner_rules, inner_kf) = parse_stylesheet_with_containers(
            inner,
            viewport,
            media_type,
            overrides,
            containers,
            true,
            depth + 1,
        );
        rules.extend(inner_rules);
        for (k, v) in inner_kf {
            keyframes.entry(k).or_insert(v);
        }
    };
    if let Some(prelude) = at_rule_prelude(at, "media") {
        if media_query_applies_with(prelude, viewport, media_type, overrides) {
            recurse(rules, keyframes, containers);
        }
    } else if let Some(prelude) = at_rule_prelude(at, "supports") {
        if supports_condition_applies(prelude) {
            recurse(rules, keyframes, containers);
        }
    } else if let Some(prelude) = at_rule_prelude(at, "layer") {
        layers::enter(prelude);
        recurse(rules, keyframes, containers);
        layers::leave();
    } else if let Some(prelude) = at_rule_prelude(at, "scope") {
        if let Some((root, limit)) = scope::parse_prelude(prelude) {
            if depth >= MAX_PARSE_DEPTH {
                let _ = std::io::Write::write_fmt(
                    &mut std::io::stderr(),
                    format_args!(
                        "diting: css nesting over {MAX_PARSE_DEPTH} deep - inner rules dropped\n"
                    ),
                );
                return;
            }
            let (mut inner_rules, inner_kf) = parse_stylesheet_with_containers(
                inner,
                viewport,
                media_type,
                overrides,
                containers,
                true,
                depth + 1,
            );
            for r in &mut inner_rules {
                r.selector = scope::rewrite(&r.selector, &root, limit.as_deref());
            }
            inner_rules.retain(|r| !r.selector.is_empty());
            rules.extend(inner_rules);
            for (k, v) in inner_kf {
                keyframes.entry(k).or_insert(v);
            }
        }
    } else if let Some(prelude) = at_rule_prelude(at, "keyframes") {
        // `from`/`to`/`NN%` stops; a stop that fails to parse is skipped,
        // not fatal — the sampler works with however many stops survive.
        if let Some(kf) = parse_keyframes_body(inner) {
            let name = prelude.trim();
            if !name.is_empty() {
                keyframes.insert(name.to_string(), kf);
            }
        }
    } else if let Some(prelude) = at_rule_prelude(at, "property") {
        props::define_from_rule(prelude, inner);
    } else if let Some(prelude) = at_rule_prelude(at, "container") {
        parse_container_rule(
            prelude, inner, viewport, media_type, overrides, containers, depth,
        );
    }
    // Other at-rules carry no layout-relevant rules for us; drop them.
}

/// Parse one `@container` prelude + body into the container table. The body
/// recurses through the ordinary parser: plain rules land on this rule,
/// nested `@container` rules AND-compose their conditions with ours (v1
/// approximation of nearest-container semantics for the nested spelling),
/// and `@media` inside the body resolves at parse time as usual. A prelude
/// whose condition fails to parse (style queries, range triples) drops the
/// whole rule — the conservative "never matches", not "always matches".
fn parse_container_rule(
    prelude: &str,
    inner: &str,
    viewport: (f32, f32),
    media_type: CssMediaType,
    overrides: &MediaOverrides,
    containers: &mut Vec<ContainerRule>,
    depth: usize,
) {
    let prelude = prelude.trim();
    let (name, cond_text) = split_container_prelude(prelude);
    if let Some(text) = cond_text
        && parse_container_condition(text).is_none()
    {
        return;
    }
    let mut nested = Vec::new();
    // v1: @keyframes inside a container body is dropped (rare in practice;
    // the plain rules are what the gated cascade needs).
    if depth >= MAX_PARSE_DEPTH {
        let _ = std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!("diting: css nesting over {MAX_PARSE_DEPTH} deep - inner rules dropped\n"),
        );
        return;
    }
    let (plain, _) = parse_stylesheet_with_containers(
        inner,
        viewport,
        media_type,
        overrides,
        &mut nested,
        true,
        depth + 1,
    );
    let own = ContainerRule {
        name: name.clone(),
        condition: cond_text.and_then(parse_container_condition),
        rules: plain,
    };
    for mut n in nested {
        n.name = n.name.take().or_else(|| name.clone());
        n.condition = merge_conditions(own.condition.as_ref(), n.condition.take());
        containers.push(n);
    }
    // A container whose body holds ONLY nested @container rules contributes
    // nothing of its own — pushing the empty shell would sit in the plan as
    // a no-op entry.
    if !own.rules.is_empty() {
        containers.push(own);
    }
}

fn merge_conditions(
    outer: Option<&ContainerCondition>,
    inner: Option<ContainerCondition>,
) -> Option<ContainerCondition> {
    match (outer, inner) {
        (None, i) => i,
        (Some(o), None) => Some(o.clone()),
        (Some(o), Some(mut i)) => {
            i.0.extend_from_slice(&o.0);
            Some(i)
        }
    }
}

/// `@container` prelude = `[<name>]? <condition>?`. A leading `(` means no
/// name; otherwise the first identifier is the name and the rest (if any)
/// is the condition.
fn split_container_prelude(prelude: &str) -> (Option<String>, Option<&str>) {
    let p = prelude.trim();
    if p.is_empty() {
        return (None, None);
    }
    if p.starts_with('(') {
        return (None, Some(p));
    }
    match p.find(char::is_whitespace) {
        Some(i) => {
            let name = &p[..i];
            let rest = p[i..].trim();
            let ident = !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '-' || c == '_');
            if ident && (rest.is_empty() || rest.starts_with('(')) {
                (
                    Some(name.to_string()),
                    if rest.is_empty() { None } else { Some(rest) },
                )
            } else {
                (None, Some(p))
            }
        }
        None => (Some(p.to_string()), None),
    }
}

/// AND-split a condition on top-level `and` (paren-depth aware), then parse
/// each feature. OR-spelling and style queries parse-fail → the rule drops.
pub(super) fn parse_container_condition(text: &str) -> Option<ContainerCondition> {
    let mut feats = Vec::new();
    for part in split_top_level_and(text) {
        feats.push(parse_container_feature(part)?);
    }
    if feats.is_empty() {
        return None;
    }
    Some(ContainerCondition(feats))
}

fn split_top_level_and(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ if depth == 0
                && i > 0
                && bytes[i - 1].is_ascii_whitespace()
                && bytes.len() - i >= 4
                && bytes[i..i + 3].eq_ignore_ascii_case(b"and")
                && bytes[i + 3].is_ascii_whitespace() =>
            {
                parts.push(&text[start..i]);
                i += 3;
                start = i;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(text[start..].trim());
    parts.into_iter().filter(|p| !p.trim().is_empty()).collect()
}

fn parse_container_feature(f: &str) -> Option<ContainerFeature> {
    let f = f.trim();
    let f = if f.starts_with('(') && f.ends_with(')') && f.len() > 1 {
        f[1..f.len() - 1].trim()
    } else {
        f
    };
    if let Some((name, value)) = f.split_once(':') {
        let px = parse_px(value.trim())?;
        let feat = |axis, cmp| Some(ContainerFeature { axis, cmp, px });
        return match name.trim() {
            "min-width" | "min-inline-size" => feat(ContainerAxis::Width, ContainerCmp::Ge),
            "max-width" | "max-inline-size" => feat(ContainerAxis::Width, ContainerCmp::Le),
            "width" | "inline-size" => feat(ContainerAxis::Width, ContainerCmp::Eq),
            "min-height" | "min-block-size" => feat(ContainerAxis::Height, ContainerCmp::Ge),
            "max-height" | "max-block-size" => feat(ContainerAxis::Height, ContainerCmp::Le),
            "height" | "block-size" => feat(ContainerAxis::Height, ContainerCmp::Eq),
            _ => None,
        };
    }
    // Range syntax: (width >= 300px) or (300px <= width). Multi-value
    // triples (`300px <= width <= 500px`) fail the single-split parse.
    for (sym, cmp) in [
        (">=", ContainerCmp::Ge),
        ("<=", ContainerCmp::Le),
        (">", ContainerCmp::Gt),
        ("<", ContainerCmp::Lt),
        ("=", ContainerCmp::Eq),
    ] {
        if let Some((l, r)) = f.split_once(sym) {
            let (l, r) = (l.trim(), r.trim());
            if let Some(axis) = container_axis_of(l) {
                return Some(ContainerFeature {
                    axis,
                    cmp,
                    px: parse_px(r)?,
                });
            }
            if let Some(axis) = container_axis_of(r) {
                let flipped = match cmp {
                    ContainerCmp::Ge => ContainerCmp::Le,
                    ContainerCmp::Le => ContainerCmp::Ge,
                    ContainerCmp::Gt => ContainerCmp::Lt,
                    ContainerCmp::Lt => ContainerCmp::Gt,
                    ContainerCmp::Eq => ContainerCmp::Eq,
                };
                return Some(ContainerFeature {
                    axis,
                    cmp: flipped,
                    px: parse_px(l)?,
                });
            }
        }
    }
    None
}

fn container_axis_of(s: &str) -> Option<ContainerAxis> {
    match s.trim() {
        "width" | "inline-size" => Some(ContainerAxis::Width),
        "height" | "block-size" => Some(ContainerAxis::Height),
        _ => None,
    }
}

fn at_rule_prelude<'a>(at: &'a str, name: &str) -> Option<&'a str> {
    if !at
        .as_bytes()
        .get(..name.len())
        .is_some_and(|b| b.eq_ignore_ascii_case(name.as_bytes()))
    {
        return None;
    }
    let rest = &at[name.len()..];
    if !rest.is_empty() && !rest.starts_with(|c: char| c.is_ascii_whitespace() || c == '(') {
        return None;
    }
    let prelude = rest.trim();
    Some(prelude.strip_suffix('{').unwrap_or(prelude).trim())
}
