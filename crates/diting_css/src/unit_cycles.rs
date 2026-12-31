//! Font-size / line-height unit dependency cycle detection (CSS Properties &
//! Values 1 §4.3) and scoped document base-URL tracking for inline styles.

use std::cell::RefCell;
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::cascade::CascadeCandidate;
use crate::geom::{Color, LineHeightSpec};
use crate::parsed_decl::{CssWideKeyword, ParsedDecl, ParsedDeclBlock};
use crate::props;
use crate::props_syntax::{contains_unit_in, strip_css_comments};
use crate::{ComputedStyle, CustomProps, FontCtx};

thread_local! {
    static DOC_BASE_URL: RefCell<Option<Arc<str>>> = const { RefCell::new(None) };
    static RULE_BASE_URL: RefCell<Option<Arc<str>>> = const { RefCell::new(None) };
}

struct DocBaseGuard(Option<Arc<str>>);
impl Drop for DocBaseGuard {
    fn drop(&mut self) {
        DOC_BASE_URL.with(|c| *c.borrow_mut() = self.0.take());
    }
}

struct RuleBaseGuard(Option<Arc<str>>);
impl Drop for RuleBaseGuard {
    fn drop(&mut self) {
        RULE_BASE_URL.with(|c| *c.borrow_mut() = self.0.take());
    }
}

/// Run `f` with the active document base URL set for inline `style="..."`
/// relative URL resolution (`url-resolution.html`).
pub fn with_doc_base_url<R>(base_url: Option<&str>, f: impl FnOnce() -> R) -> R {
    let next = base_url.filter(|s| !s.is_empty()).map(Arc::from);
    let prev = DOC_BASE_URL.with(|c| std::mem::replace(&mut *c.borrow_mut(), next));
    let _guard = DocBaseGuard(prev);
    f()
}

pub(crate) fn with_rule_base_url<R>(base_url: Option<&str>, f: impl FnOnce() -> R) -> R {
    let next = base_url.filter(|s| !s.is_empty()).map(Arc::from);
    let prev = RULE_BASE_URL.with(|c| std::mem::replace(&mut *c.borrow_mut(), next));
    let _guard = RuleBaseGuard(prev);
    f()
}

pub(crate) fn current_doc_base_url() -> Option<Arc<str>> {
    DOC_BASE_URL.with(|c| c.borrow().clone())
}

pub(crate) fn effective_base_url() -> Option<Arc<str>> {
    RULE_BASE_URL
        .with(|c| c.borrow().clone())
        .or_else(current_doc_base_url)
}

const FONT_UNITS_NON_ROOT: &[&str] = &["em", "ex", "ch", "cap", "ic", "lh"];
const FONT_UNITS_ROOT: &[&str] = &[
    "em", "ex", "ch", "cap", "ic", "lh", "rem", "rex", "rch", "rcap", "ric", "rlh",
];
const LH_UNITS_NON_ROOT: &[&str] = &["lh"];
const LH_UNITS_ROOT: &[&str] = &["lh", "rlh"];

pub(crate) type RawCustomEntry<'a> = (u64, &'a str, Option<&'a str>);

/// Inline-1 storage for cascaded custom property declarations across layers:
/// 99.9% of elements declare a custom property in at most one layer, avoiding
/// a heap `Vec` allocation per property.
pub(crate) enum RawCustomStack<'a> {
    One(RawCustomEntry<'a>),
    Many(Vec<RawCustomEntry<'a>>),
}

impl<'a> RawCustomStack<'a> {
    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::One(_) => 1,
            Self::Many(v) => v.len(),
        }
    }

    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Self::One(_) => false,
            Self::Many(v) => v.is_empty(),
        }
    }

    #[inline(always)]
    pub(crate) fn last(&self) -> RawCustomEntry<'a> {
        match self {
            Self::One(e) => *e,
            Self::Many(v) => v[v.len() - 1],
        }
    }

    #[inline(always)]
    pub(crate) fn get(&self, idx: usize) -> RawCustomEntry<'a> {
        match self {
            Self::One(e) => *e,
            Self::Many(v) => v[idx],
        }
    }

    #[inline]
    pub(crate) fn rposition_other_layer(&self, cur_idx: usize, cur_layer: u64) -> Option<usize> {
        match self {
            Self::One(_) => None,
            Self::Many(v) => v[..cur_idx].iter().rposition(|(l, _, _)| *l != cur_layer),
        }
    }

    #[inline]
    fn push_in_layer(&mut self, entry: RawCustomEntry<'a>) {
        match self {
            Self::One(e) => {
                if e.0 == entry.0 {
                    *e = entry;
                } else {
                    let prev = *e;
                    *self = Self::Many(vec![prev, entry]);
                }
            }
            Self::Many(v) => {
                if let Some(last) = v.last_mut()
                    && last.0 == entry.0
                {
                    *last = entry;
                } else {
                    v.push(entry);
                }
            }
        }
    }
}

pub(crate) type RawCustomMap<'a> = FxHashMap<&'a str, RawCustomStack<'a>>;

#[derive(Default)]
pub(crate) struct UnitCycleResult {
    pub font_size_cyclic: bool,
    pub line_height_cyclic: bool,
    pub cyclic_custom_props: FxHashSet<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CustomLayerKey {
    important: bool,
    encap: i8,
    layer: u32,
    inline: bool,
}

fn custom_layer_key_id(lk: CustomLayerKey) -> u64 {
    ((lk.important as u64) << 48)
        | (((lk.encap as u8) as u64) << 40)
        | ((lk.inline as u64) << 32)
        | (lk.layer as u64)
}

/// Cascade raw `--*` custom property declarations across normal + `!important`
/// passes, preserving layer-aware `revert` / `revert-layer` and each declaring
/// rule's stylesheet `base_url` (or document base URL for inline styles).
/// Borrows `&'a str` directly from `ParsedDeclBlock` with zero `String`/`Arc`
/// cloning and inline-1 single-layer storage.
pub(crate) fn collect_cascaded_custom<'a>(
    candidates: &'a [CascadeCandidate<'a>],
    important_order: &[&'a CascadeCandidate<'a>],
    inline_block: Option<&'a ParsedDeclBlock>,
    doc_base: Option<&'a str>,
) -> RawCustomMap<'a> {
    let mut est = 0usize;
    let mut any_revert = false;
    for c in candidates {
        if c.block.has_custom_prop_decl() {
            for d in c.block.decls() {
                if d.is_custom {
                    est += 1;
                    any_revert |= d.has_revert;
                }
            }
        }
    }
    if let Some(ib) = inline_block
        && ib.has_custom_prop_decl()
    {
        for d in ib.decls() {
            if d.is_custom {
                est += 1;
                any_revert |= d.has_revert;
            }
        }
    }
    if est == 0 {
        return FxHashMap::default();
    }
    if !any_revert {
        let mut out: RawCustomMap<'a> =
            FxHashMap::with_capacity_and_hasher(est, Default::default());
        let mut push_block = |lk: CustomLayerKey,
                              block: &'a ParsedDeclBlock,
                              want_imp: bool,
                              base: Option<&'a str>| {
            if want_imp {
                if !block.has_custom_important() {
                    return;
                }
            } else if !block.has_custom_normal() {
                return;
            }
            let lid = custom_layer_key_id(lk);
            for decl in block.decls() {
                if decl.is_custom && decl.important == want_imp {
                    let entry = (lid, decl.value.as_str(), base);
                    if let Some(stack) = out.get_mut(decl.name.as_str()) {
                        stack.push_in_layer(entry);
                    } else {
                        out.insert(decl.name.as_str(), RawCustomStack::One(entry));
                    }
                }
            }
        };
        for c in candidates {
            let lk = CustomLayerKey {
                important: false,
                encap: c.encap_rank,
                layer: c.layer_rank,
                inline: false,
            };
            push_block(lk, c.block, false, c.base_url);
        }
        if let Some(inline) = inline_block {
            let lk = CustomLayerKey {
                important: false,
                encap: 0,
                layer: u32::MAX,
                inline: true,
            };
            push_block(lk, inline, false, doc_base);
        }
        for c in important_order {
            let lk = CustomLayerKey {
                important: true,
                encap: c.encap_rank,
                layer: c.layer_rank,
                inline: false,
            };
            push_block(lk, c.block, true, c.base_url);
        }
        if let Some(inline) = inline_block {
            let lk = CustomLayerKey {
                important: true,
                encap: 0,
                layer: u32::MAX,
                inline: true,
            };
            push_block(lk, inline, true, doc_base);
        }
        return out;
    }

    collect_cascaded_custom_with_revert(candidates, important_order, inline_block, doc_base, est)
}

#[cold]
#[inline(never)]
fn collect_cascaded_custom_with_revert<'a>(
    candidates: &'a [CascadeCandidate<'a>],
    important_order: &[&'a CascadeCandidate<'a>],
    inline_block: Option<&'a ParsedDeclBlock>,
    doc_base: Option<&'a str>,
    est: usize,
) -> RawCustomMap<'a> {
    let mut seq: Vec<(CustomLayerKey, &'a str, &'a str, Option<&'a str>)> = Vec::with_capacity(est);
    let mut push_block =
        |lk: CustomLayerKey, block: &'a ParsedDeclBlock, want_imp: bool, base: Option<&'a str>| {
            if want_imp {
                if !block.has_custom_important() {
                    return;
                }
            } else if !block.has_custom_normal() {
                return;
            }
            for decl in block.decls() {
                if decl.is_custom && decl.important == want_imp {
                    seq.push((lk, decl.name.as_str(), decl.value.as_str(), base));
                }
            }
        };
    for c in candidates {
        let lk = CustomLayerKey {
            important: false,
            encap: c.encap_rank,
            layer: c.layer_rank,
            inline: false,
        };
        push_block(lk, c.block, false, c.base_url);
    }
    if let Some(inline) = inline_block {
        let lk = CustomLayerKey {
            important: false,
            encap: 0,
            layer: u32::MAX,
            inline: true,
        };
        push_block(lk, inline, false, doc_base);
    }
    for c in important_order {
        let lk = CustomLayerKey {
            important: true,
            encap: c.encap_rank,
            layer: c.layer_rank,
            inline: false,
        };
        push_block(lk, c.block, true, c.base_url);
    }
    if let Some(inline) = inline_block {
        let lk = CustomLayerKey {
            important: true,
            encap: 0,
            layer: u32::MAX,
            inline: true,
        };
        push_block(lk, inline, true, doc_base);
    }

    let mut killed = vec![false; seq.len()];
    for i in 0..seq.len() {
        let kw = seq[i].2.trim();
        if kw.eq_ignore_ascii_case("revert") {
            let name = seq[i].1;
            for j in 0..i {
                if seq[j].1 == name {
                    killed[j] = true;
                }
            }
        } else if kw.eq_ignore_ascii_case("revert-layer") {
            let lk = seq[i].0;
            let name = seq[i].1;
            let mut found_earlier = false;
            for j in 0..i {
                if seq[j].1 == name {
                    if seq[j].0 == lk {
                        killed[j] = true;
                    } else if !killed[j] {
                        found_earlier = true;
                    }
                }
            }
            if found_earlier {
                killed[i] = true;
            }
        }
    }
    let mut out: RawCustomMap<'a> =
        FxHashMap::with_capacity_and_hasher(seq.len(), Default::default());
    for (i, (lk, name, val, base)) in seq.into_iter().enumerate() {
        if !killed[i] {
            let entry = (custom_layer_key_id(lk), val, base);
            if let Some(stack) = out.get_mut(name) {
                stack.push_in_layer(entry);
            } else {
                out.insert(name, RawCustomStack::One(entry));
            }
        }
    }
    out
}

/// Find the winning declaration for `prop_name` in cascade order (normal rules,
/// normal inline, `!important` rules, `!important` inline).
pub(crate) fn winning_prop_decl<'a>(
    candidates: &'a [CascadeCandidate<'a>],
    important_order: &[&'a CascadeCandidate<'a>],
    inline_block: Option<&'a ParsedDeclBlock>,
    prop_name: &str,
) -> Option<&'a ParsedDecl> {
    let mut win: Option<&'a ParsedDecl> = None;
    for c in candidates {
        for d in c.block.decls() {
            if !d.important && d.name == prop_name {
                win = Some(d);
            }
        }
    }
    if let Some(ib) = inline_block {
        for d in ib.decls() {
            if !d.important && d.name == prop_name {
                win = Some(d);
            }
        }
    }
    for c in important_order {
        for d in c.block.decls() {
            if d.important && d.name == prop_name {
                win = Some(d);
            }
        }
    }
    if let Some(ib) = inline_block {
        for d in ib.decls() {
            if d.important && d.name == prop_name {
                win = Some(d);
            }
        }
    }
    win
}

/// Extract all `--*` custom property names referenced inside `var(...)` calls
/// in `raw` (including inside fallback expressions), skipping strings/comments.
pub(crate) fn extract_var_refs(raw: &str) -> Vec<String> {
    let clean = strip_css_comments(raw);
    let bytes = clean.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q || matches!(b, b'\n' | b'\r' | 0x0C) {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if i + 4 <= bytes.len()
            && bytes[i..i + 4].eq_ignore_ascii_case(b"var(")
            && (i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'-'
                    || bytes[i - 1] == b'_'))
        {
            let mut j = i + 4;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j + 2 < bytes.len() && bytes[j] == b'-' && bytes[j + 1] == b'-' {
                let start = j;
                j += 2;
                while j < bytes.len()
                    && !bytes[j].is_ascii_whitespace()
                    && !matches!(
                        bytes[j],
                        b',' | b')' | b'(' | b'[' | b']' | b'{' | b'}' | b';'
                    )
                {
                    j += 1;
                }
                if j > start + 2 {
                    let nm = &clean[start..j];
                    if !out.iter().any(|x| x == nm) {
                        out.push(nm.to_string());
                    }
                }
            }
            i += 4;
            continue;
        }
        i += 1;
    }
    out
}

const MAX_UNIT_CYCLE_DEPTH: usize = 128;
const MAX_UNIT_CYCLE_STEPS: usize = 4096;

/// True when `raw_val` (on a typed registered property declared on THIS element)
/// directly uses a unit in `units`, OR pulls tokens from an unregistered / `*`
/// custom property (local or inherited) that contain a unit in `units`.
///
/// Uses per-pass memoization plus depth and step caps so diamond `var()` DAGs
/// run in `O(V + E)` rather than `O(2^N)` and deep linear chains cannot overflow
/// the stack.
#[allow(clippy::too_many_arguments)] // Recursive var()/unit cycle probe passing borrowed cascade tables
fn raw_or_unregistered_tokens_use_units(
    raw_val: &str,
    units: &[&str],
    raw_custom: &RawCustomMap<'_>,
    parent_custom: &CustomProps,
    visiting: &mut Vec<String>,
    memo: &mut FxHashMap<String, bool>,
    depth: usize,
    steps: &mut usize,
    saw_cycle: &mut bool,
) -> bool {
    if depth >= MAX_UNIT_CYCLE_DEPTH || *steps >= MAX_UNIT_CYCLE_STEPS {
        return false;
    }
    *steps += 1;
    if contains_unit_in(raw_val, units) {
        return true;
    }
    for dep in extract_var_refs(raw_val) {
        if *steps >= MAX_UNIT_CYCLE_STEPS {
            return false;
        }
        if visiting.iter().any(|v| v == &dep) {
            *saw_cycle = true;
            continue;
        }
        if let Some(&cached) = memo.get(&dep) {
            if cached {
                return true;
            }
            continue;
        }
        visiting.push(dep.clone());
        let mut dep_saw_cycle = false;
        let hit = if let Some(entries) = raw_custom.get(dep.as_str()).filter(|e| !e.is_empty()) {
            let dep_raw = entries.last().1;
            raw_or_unregistered_tokens_use_units(
                dep_raw,
                units,
                raw_custom,
                parent_custom,
                visiting,
                memo,
                depth + 1,
                steps,
                &mut dep_saw_cycle,
            )
        } else if !props::is_registered_typed(&dep) {
            // Inherited unregistered or `*` custom property substitutes raw tokens
            // into this element's typed registered property (e.g. `var(--unregistered-em)`).
            parent_custom
                .get(&dep)
                .is_some_and(|pv| contains_unit_in(pv, units))
        } else {
            false
        };
        visiting.pop();
        if dep_saw_cycle {
            *saw_cycle = true;
        }
        if hit || !dep_saw_cycle {
            memo.insert(dep, hit);
        }
        if hit {
            return true;
        }
    }
    false
}

/// Trace whether custom property `name` (declared on THIS element) depends on
/// `font-size` or `line-height` via a typed registered custom property declared
/// on THIS element. Records every custom property on a cycle chain into `cycle_out`.
#[allow(clippy::too_many_arguments)] // Recursive custom-property cycle tracer carrying borrowed DFS state
fn trace_prop_unit_cycle(
    name: &str,
    units: &[&str],
    raw_custom: &RawCustomMap<'_>,
    parent_custom: &CustomProps,
    visiting: &mut Vec<String>,
    cycle_memo: &mut FxHashMap<String, bool>,
    token_memo: &mut FxHashMap<String, bool>,
    cycle_out: &mut FxHashSet<String>,
    depth: usize,
    steps: &mut usize,
    saw_cycle: &mut bool,
) -> bool {
    if depth >= MAX_UNIT_CYCLE_DEPTH || *steps >= MAX_UNIT_CYCLE_STEPS {
        return false;
    }
    if visiting.iter().any(|v| v == name) {
        *saw_cycle = true;
        return false;
    }
    if let Some(&cached) = cycle_memo.get(name) {
        if cached {
            cycle_out.insert(name.to_string());
        }
        return cached;
    }
    *steps += 1;
    let Some(entries) = raw_custom.get(name).filter(|e| !e.is_empty()) else {
        // Inherited properties were already computed on an ancestor — never cyclic with self.
        return false;
    };
    let raw = entries.last().1;
    let kw = raw.trim().to_ascii_lowercase();
    if matches!(kw.as_str(), "initial" | "inherit" | "unset" | "revert") {
        cycle_memo.insert(name.to_string(), false);
        return false;
    }
    visiting.push(name.to_string());
    let mut is_cyclic = false;
    let mut local_saw_cycle = false;
    if props::is_registered_typed(name) {
        let mut tok_cycle = false;
        if raw_or_unregistered_tokens_use_units(
            raw,
            units,
            raw_custom,
            parent_custom,
            &mut Vec::new(),
            token_memo,
            0,
            steps,
            &mut tok_cycle,
        ) {
            is_cyclic = true;
        }
    }
    for dep in extract_var_refs(raw) {
        if *steps >= MAX_UNIT_CYCLE_STEPS {
            break;
        }
        let mut dep_saw_cycle = false;
        if trace_prop_unit_cycle(
            &dep,
            units,
            raw_custom,
            parent_custom,
            visiting,
            cycle_memo,
            token_memo,
            cycle_out,
            depth + 1,
            steps,
            &mut dep_saw_cycle,
        ) {
            is_cyclic = true;
        }
        if dep_saw_cycle {
            local_saw_cycle = true;
        }
    }
    visiting.pop();
    if local_saw_cycle {
        *saw_cycle = true;
    }
    if is_cyclic {
        cycle_out.insert(name.to_string());
    }
    if is_cyclic || !local_saw_cycle {
        cycle_memo.insert(name.to_string(), is_cyclic);
    }
    is_cyclic
}

/// Detect CSS Properties & Values 1 §4.3 dependency cycles between `font-size` /
/// `line-height` and registered typed custom properties declared on this element.
pub(crate) fn detect_unit_cycles(
    is_root: bool,
    fs_win: Option<&ParsedDecl>,
    lh_win: Option<&ParsedDecl>,
    raw_custom: &RawCustomMap<'_>,
    parent_custom: &CustomProps,
) -> UnitCycleResult {
    let mut res = UnitCycleResult::default();
    if raw_custom.is_empty() {
        return res;
    }
    if let Some(d) = fs_win
        && d.has_var
    {
        let units = if is_root {
            FONT_UNITS_ROOT
        } else {
            FONT_UNITS_NON_ROOT
        };
        let mut cycle_memo = FxHashMap::default();
        let mut token_memo = FxHashMap::default();
        let mut steps = 0usize;
        for dep in extract_var_refs(&d.value) {
            let mut visiting = Vec::new();
            let mut saw_cycle = false;
            if trace_prop_unit_cycle(
                &dep,
                units,
                raw_custom,
                parent_custom,
                &mut visiting,
                &mut cycle_memo,
                &mut token_memo,
                &mut res.cyclic_custom_props,
                0,
                &mut steps,
                &mut saw_cycle,
            ) {
                res.font_size_cyclic = true;
            }
        }
    }
    if let Some(d) = lh_win
        && d.has_var
    {
        let units = if is_root {
            LH_UNITS_ROOT
        } else {
            LH_UNITS_NON_ROOT
        };
        let mut cycle_memo = FxHashMap::default();
        let mut token_memo = FxHashMap::default();
        let mut steps = 0usize;
        for dep in extract_var_refs(&d.value) {
            let mut visiting = Vec::new();
            let mut saw_cycle = false;
            if trace_prop_unit_cycle(
                &dep,
                units,
                raw_custom,
                parent_custom,
                &mut visiting,
                &mut cycle_memo,
                &mut token_memo,
                &mut res.cyclic_custom_props,
                0,
                &mut steps,
                &mut saw_cycle,
            ) {
                res.line_height_cyclic = true;
            }
        }
    }
    res
}

/// Pre-compute an element's `line-height` in px for `lh` unit resolution in
/// registered custom properties (returns `None` for `normal` -> `own * 1.2`).
pub(crate) fn precompute_line_height_px(
    lh_win: Option<&ParsedDecl>,
    lh_cyclic: bool,
    parent: Option<&ComputedStyle>,
    fonts: &FontCtx,
    custom_opt: Option<&CustomProps>,
) -> Option<f32> {
    let from_spec = |spec: LineHeightSpec, fs: f32| match spec {
        LineHeightSpec::Normal => None,
        LineHeightSpec::Px(px) => Some(px),
        LineHeightSpec::Number(f) => Some(f * fs),
    };
    let parent_lh = parent
        .and_then(|p| p.line_height)
        .and_then(|spec| from_spec(spec, fonts.own));
    if lh_cyclic {
        return parent_lh;
    }
    let Some(decl) = lh_win else {
        return parent_lh;
    };
    if let Some(kw) = decl.css_wide {
        return match kw {
            CssWideKeyword::Initial => None,
            CssWideKeyword::Inherit | CssWideKeyword::Unset | CssWideKeyword::Revert => parent_lh,
            CssWideKeyword::RevertLayer => parent_lh,
        };
    }
    let val_owned;
    let raw = if decl.has_var {
        let custom = custom_opt?;
        val_owned = crate::vars::substitute_vars(&decl.value, custom, 0)?;
        val_owned.as_str()
    } else {
        decl.value.as_str()
    };
    let t = raw.trim();
    if t.eq_ignore_ascii_case("normal") {
        return None;
    }
    if let Some(l) = crate::geom::parse_css_length(t) {
        if let crate::geom::Length::Px(px) = crate::geom::resolve_len(l, fonts) {
            return (px >= 0.0).then_some(px);
        }
        if let crate::geom::Length::Percent(p) = crate::geom::resolve_len(l, fonts) {
            return (p >= 0.0).then_some(p / 100.0 * fonts.own);
        }
    }
    if let Ok(f) = t.parse::<f32>()
        && f.is_finite()
        && f >= 0.0
    {
        return Some(f * fonts.own);
    }
    parent_lh
}

/// Pre-compute an element's `color` (when non-`var()`) for `currentcolor`
/// resolution inside registered `<color>` custom properties.
pub(crate) fn precompute_color(
    color_win: Option<&ParsedDecl>,
    parent: Option<&ComputedStyle>,
    dark_scheme: bool,
) -> Color {
    let parent_c = parent.and_then(|p| p.color).unwrap_or(Color(0, 0, 0, 255));
    let Some(decl) = color_win else {
        return parent_c;
    };
    if decl.has_var {
        return parent_c;
    }
    if let Some(kw) = decl.css_wide {
        return match kw {
            CssWideKeyword::Initial => Color(0, 0, 0, 255),
            _ => parent_c,
        };
    }
    let t = decl.value.trim();
    if t.eq_ignore_ascii_case("currentcolor") {
        return parent_c;
    }
    crate::color_modern::parse_with_scheme(t, dark_scheme)
        .map(|(c, _)| c)
        .or_else(|| crate::parse_color(t))
        .unwrap_or(parent_c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decl(name: &str, value: &str) -> ParsedDecl {
        ParsedDecl {
            name: name.to_string(),
            value: value.to_string(),
            important: false,
            is_custom: name.starts_with("--"),
            has_var: value.contains("var("),
            has_revert: false,
            css_wide: None,
        }
    }

    #[test]
    fn detect_unit_cycles_handles_diamond_dag_and_deep_chain_without_explosion() {
        // 30-level diamond DAG would take 2^30 calls without memoization.
        let mut owned: Vec<(String, String)> = Vec::new();
        for i in 0..30 {
            owned.push((
                format!("--d{i}"),
                format!("var(--d{}) var(--d{})", i + 1, i + 1),
            ));
        }
        owned.push(("--d30".to_string(), "10px".to_string()));
        let raw_custom: RawCustomMap<'_> = owned
            .iter()
            .map(|(k, v)| (k.as_str(), RawCustomStack::One((0, v.as_str(), None))))
            .collect();
        let fs = decl("font-size", "var(--d0)");
        let started = std::time::Instant::now();
        let res = detect_unit_cycles(false, Some(&fs), None, &raw_custom, &CustomProps::new());
        assert!(!res.font_size_cyclic);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(200),
            "diamond DAG took too long: {:?}",
            started.elapsed()
        );

        // 2,000-level linear chain must not overflow the stack.
        let mut chain_owned: Vec<(String, String)> = Vec::new();
        for i in 0..2000 {
            chain_owned.push((format!("--c{i}"), format!("var(--c{})", i + 1)));
        }
        chain_owned.push(("--c2000".to_string(), "10px".to_string()));
        let chain: RawCustomMap<'_> = chain_owned
            .iter()
            .map(|(k, v)| (k.as_str(), RawCustomStack::One((0, v.as_str(), None))))
            .collect();
        let fs_chain = decl("font-size", "var(--c0)");
        let _ = detect_unit_cycles(false, Some(&fs_chain), None, &chain, &CustomProps::new());
    }
}
