//! Page readiness state machine, HTML `<meta http-equiv="refresh">` parsing,
//! `WaitUntil` post-commit settlement, and clean rendered-text export.
//!
//! Centralizes lifecycle and readiness logic inside `diting_page::Page` (R4:
//! single owner per runtime concern) so product faces never reach into
//! `JsRuntime` internals (`__MT_STATE`, `__diting_settle_quiet`) or carry
//! site/framework class-name scrapers.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use diting_dom::{DomTree, EmbeddedDoc, NodeData, NodeId};
use url::Url;

use crate::lifecycle::WaitUntil;

use super::Page;

const EMPTY_TEXT_GRACE_MS: u64 = 6_000;
const SHORT_TEXT_CHARS: usize = 1_200;
const SHELL_BYTES: usize = 200;
const ROUTE_SHELL_GRACE_MS: u64 = 15_000;
const MAIN_OUTLET_GRACE_MS: u64 = 8_000;
const SOON_WORK_MS: u64 = 3_500;
const DELAYED_SHELL_GRACE_MS: u64 = 11_000;
const IN_FLIGHT_NET_GRACE_MS: u64 = 3_500;
const IN_FLIGHT_NET_MAX_AGE_MS: u64 = 5_000;
/// Consecutive unchanged 250ms ticks (~500ms) after which a full (`>= 1200` char)
/// page with no pending modules or empty outlets treats remaining in-flight
/// requests as background telemetry rather than render-blocking data fetches.
const STEADY_FULL_TEXT_SLICES: u32 = 2;
/// Consecutive unchanged 250ms ticks (~1s) after which a populated (`>= 200B`)
/// page with no in-flight network, pending modules, delayed one-shot timers, or
/// empty outlets treats remaining timers as background heartbeats.
const STEADY_SHORT_TEXT_SLICES: u32 = 4;
const MAIN_OUTLET_MIN_CHARS: usize = 40;
const META_REFRESH_STUB_MAX_CHARS: usize = 400;
const META_REFRESH_MAX_DELAY_SECS: f64 = 10.0;
const NON_SUCCESS_REPLACEMENT_WAIT_MS: u64 = 1_500;
const MAX_READINESS_REDIRECT_HOPS: usize = 4;

fn uses_non_success_replacement_wait(status: u16) -> bool {
    (300..=599).contains(&status)
}

/// Parse an HTML `<meta http-equiv="refresh" content="...">` value per
/// HTML Living Standard §4.2.5.3 ("Pragma directives").
///
/// Returns `Some((delay_seconds, optional_target_url))` when valid, supporting
/// fractional delays, `;` or `,` delimiters, optional `url=` prefix, and
/// single/double quoted URLs.
pub(super) fn parse_meta_refresh_content(content: &str) -> Option<(f64, Option<String>)> {
    let s = content.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let bytes = s.as_bytes();
    let int_len = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if int_len == 0 {
        return None;
    }
    let mut num_end = int_len;
    if bytes.get(num_end) == Some(&b'.') {
        let frac_len = bytes[num_end + 1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if frac_len > 0 {
            num_end += 1 + frac_len;
        }
    }
    let delay_secs: f64 = s[..num_end].parse().ok()?;
    if !delay_secs.is_finite() || delay_secs < 0.0 {
        return None;
    }
    // HTML §4.2.5.3 step 8: skip any remaining ASCII digits and U+002E FULL STOP.
    let mut rest = &s[num_end..];
    rest = rest.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if rest.is_empty() {
        return Some((delay_secs, None));
    }
    let sep = rest.as_bytes()[0];
    if sep != b';' && sep != b',' {
        return None;
    }
    rest = rest[1..].trim_start_matches(|c: char| c.is_ascii_whitespace());
    if rest.is_empty() {
        return Some((delay_secs, None));
    }
    // Optional `url` + optional whitespace + `=` (only consumed when `=` is present,
    // so relative targets like `0; url-guide.html` stay intact).
    if rest
        .as_bytes()
        .get(..3)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"url"))
    {
        let after_url = rest[3..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        if let Some(after_eq) = after_url.strip_prefix('=') {
            rest = after_eq.trim_start_matches(|c: char| c.is_ascii_whitespace());
        }
    }
    if let Some(quote) = rest.chars().next().filter(|&c| c == '\'' || c == '"') {
        let inner = &rest[quote.len_utf8()..];
        rest = match inner.find(quote) {
            Some(end) => &inner[..end],
            None => inner,
        };
    }
    let cleaned: String = rest
        .chars()
        .filter(|&c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let trimmed = cleaned.trim_matches(|c: char| c.is_ascii_whitespace());
    if trimmed.is_empty() {
        Some((delay_secs, None))
    } else {
        Some((delay_secs, Some(trimmed.to_string())))
    }
}

fn rendered_text_is_short(text: &str) -> bool {
    if text.len() < SHORT_TEXT_CHARS {
        return true;
    }
    if text.len() >= SHORT_TEXT_CHARS * 4 {
        return false;
    }
    text.chars().count() < SHORT_TEXT_CHARS
}

/// Snapshot of page-readiness signals collected once per settlement tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReadinessSignals {
    pub(crate) text_bytes: usize,
    pub(crate) text_short: bool,
    pub(crate) non_success_status: bool,
    pub(crate) router_outlet_empty: bool,
    pub(crate) main_outlet_empty: bool,
    pub(crate) pending_module: bool,
    pub(crate) in_flight_network: bool,
    pub(crate) soon_work: bool,
    pub(crate) delayed_oneshot: bool,
    pub(crate) output_grew: bool,
    pub(crate) steady_unchanged_slices: u32,
}

impl ReadinessSignals {
    fn unfilled(self) -> bool {
        self.router_outlet_empty || self.main_outlet_empty
    }

    fn grace_budget(self) -> Duration {
        let ms = if (self.unfilled() || self.text_bytes < SHELL_BYTES)
            && (self.pending_module || self.soon_work)
        {
            ROUTE_SHELL_GRACE_MS
        } else if self.main_outlet_empty {
            MAIN_OUTLET_GRACE_MS
        } else if self.text_short
            && (self.delayed_oneshot || self.pending_module || self.in_flight_network)
        {
            DELAYED_SHELL_GRACE_MS
        } else {
            EMPTY_TEXT_GRACE_MS
        };
        Duration::from_millis(ms)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadinessDecision {
    Ready,
    GraceExpired,
    Wait(&'static str),
}

pub(crate) fn decide_readiness(signals: ReadinessSignals, elapsed: Duration) -> ReadinessDecision {
    if elapsed >= signals.grace_budget() {
        return ReadinessDecision::GraceExpired;
    }
    if signals.pending_module {
        return ReadinessDecision::Wait("pending_module");
    }
    if signals.main_outlet_empty {
        return ReadinessDecision::Wait("main_outlet_empty");
    }
    if signals.in_flight_network && elapsed < Duration::from_millis(IN_FLIGHT_NET_GRACE_MS) {
        let full_and_steady = !signals.text_short
            && !signals.output_grew
            && !signals.non_success_status
            && !signals.unfilled()
            && signals.steady_unchanged_slices >= STEADY_FULL_TEXT_SLICES;
        if !full_and_steady {
            return ReadinessDecision::Wait("in_flight_network");
        }
    }
    if signals.non_success_status
        && (signals.soon_work || signals.delayed_oneshot)
        && elapsed < Duration::from_millis(NON_SUCCESS_REPLACEMENT_WAIT_MS)
    {
        return ReadinessDecision::Wait("non_success_replacement");
    }
    if signals.output_grew && signals.soon_work {
        return ReadinessDecision::Wait("output_grew");
    }
    if !signals.text_short {
        return ReadinessDecision::Ready;
    }
    if signals.text_bytes >= SHELL_BYTES
        && !signals.delayed_oneshot
        && !signals.unfilled()
        && (!signals.soon_work
            || (!signals.in_flight_network
                && !signals.non_success_status
                && !signals.output_grew
                && signals.steady_unchanged_slices >= STEADY_SHORT_TEXT_SLICES))
    {
        return ReadinessDecision::Ready;
    }
    if signals.router_outlet_empty {
        ReadinessDecision::Wait("router_outlet_empty")
    } else if signals.soon_work || signals.delayed_oneshot {
        ReadinessDecision::Wait("soon_work")
    } else {
        ReadinessDecision::Wait("short_shell")
    }
}

fn inline_style_hides(style: &str) -> bool {
    for decl in style.split(';') {
        let Some((prop, val)) = decl.split_once(':') else {
            continue;
        };
        let prop = prop.trim();
        let val = val
            .trim()
            .trim_end_matches("!important")
            .trim()
            .to_ascii_lowercase();
        if prop.eq_ignore_ascii_case("display") && val == "none" {
            return true;
        }
        if prop.eq_ignore_ascii_case("visibility") && matches!(val.as_str(), "hidden" | "collapse")
        {
            return true;
        }
    }
    false
}

/// Bounded O(limit) visible non-whitespace character count over `root`
/// (including Shadow DOM, `<slot>` projections, and loaded `<iframe>`/`<frame>`
/// subdocuments), stopping immediately once `limit` non-whitespace characters
/// have been observed.
fn visible_chars_bounded(
    dom: &DomTree,
    root: NodeId,
    limit: usize,
    frame_map: Option<&HashMap<NodeId, EmbeddedDoc>>,
) -> usize {
    let mut count = 0usize;
    let mut stack = vec![root];
    let max_steps = 8_192usize;
    let mut steps = 0usize;
    while let Some(nid) = stack.pop() {
        steps += 1;
        if steps > max_steps {
            break;
        }
        let Some(step) = dom.with_node(nid, |node| match &node.data {
            NodeData::Text { contents } => Some((true, contents.clone(), String::new(), false)),
            NodeData::Element { name, attrs, .. } => {
                let tag = name.local.as_str().to_ascii_lowercase();
                let skip = matches!(
                    tag.as_str(),
                    "script" | "style" | "template" | "noscript" | "head"
                ) || attrs.iter().any(|a| a.qualified_name_eq("hidden"))
                    || attrs.iter().any(|a| {
                        a.qualified_name_eq("aria-hidden")
                            && a.value.trim().eq_ignore_ascii_case("true")
                    })
                    || attrs
                        .iter()
                        .find(|a| a.qualified_name_eq("style"))
                        .is_some_and(|a| inline_style_hides(&a.value));
                Some((false, String::new(), tag, skip))
            }
            _ => None,
        }) else {
            continue;
        };
        let Some((is_text, text, tag, skip)) = step else {
            continue;
        };
        if is_text {
            for ch in text.chars() {
                if !ch.is_whitespace() {
                    count += 1;
                    if count >= limit {
                        return count;
                    }
                }
            }
            continue;
        }
        if skip {
            continue;
        }
        if matches!(tag.as_str(), "iframe" | "frame") {
            if let Some(emb) = frame_map.and_then(|m| m.get(&nid)) {
                stack.push(emb.doc_node);
                continue;
            }
        }
        let kids = if tag == "slot" {
            let assigned = dom.assigned_nodes(nid).unwrap_or_default();
            if assigned.is_empty() {
                dom.children(nid)
            } else {
                assigned
            }
        } else if let Some(sr) = dom.shadow_root(nid) {
            dom.children(sr)
        } else {
            dom.children(nid)
        };
        for child in kids.into_iter().rev() {
            stack.push(child);
        }
    }
    count
}

fn probe_dom_outlets(dom: &DomTree, frame_map: &HashMap<NodeId, EmbeddedDoc>) -> (bool, bool) {
    let outlets = dom.query_selector_all("router-outlet").unwrap_or_default();
    let mut router_outlet_empty = !outlets.is_empty();
    if router_outlet_empty {
        let view = dom.read_view();
        'outer: for ro in outlets {
            let mut cur = view.get(ro).and_then(|n| n.next_sibling);
            while let Some(sib) = cur {
                if let Some(node) = view.get(sib) {
                    if let Some(name) = node.as_element() {
                        if !name.local.as_str().eq_ignore_ascii_case("router-outlet") {
                            router_outlet_empty = false;
                            break 'outer;
                        }
                    }
                    cur = node.next_sibling;
                } else {
                    break;
                }
            }
        }
    }

    let mains = dom
        .query_selector_all("main, [role=\"main\"]")
        .unwrap_or_default();
    let main_outlet_empty = !mains.is_empty()
        && mains.into_iter().all(|m| {
            visible_chars_bounded(dom, m, MAIN_OUTLET_MIN_CHARS, Some(frame_map))
                < MAIN_OUTLET_MIN_CHARS
        });

    (router_outlet_empty, main_outlet_empty)
}

/// Normalize rendered plain text: drop blank lines, convert non-breaking spaces
/// to ASCII spaces, and format table-cell tab separators as ` | `.
pub fn collapse_rendered_whitespace(s: &str) -> String {
    s.lines()
        .map(|l| normalize_rendered_line(l.trim()))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn normalize_rendered_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{00a0}' | '\u{202f}' | '\u{2007}' | '\u{feff}' => out.push(' '),
            '\t' => {
                if matches!(chars.peek(), Some(' ' | '\u{00a0}')) {
                    chars.next();
                }
                out.push_str(" | ");
            }
            other => out.push(other),
        }
    }
    out
}

impl Page {
    /// Inspect the live DOM for an active HTML `<meta http-equiv="refresh">`
    /// redirect directive outside `<noscript>` / `<template>`.
    pub(super) fn pending_meta_refresh_redirect(&self) -> Option<(f64, String)> {
        let base_url = self.resolve_base_url().or_else(|| self.url.clone())?;
        let current_url = self.url_string();
        self.with_dom(|dom| {
            let metas = dom.query_selector_all("meta").unwrap_or_default();
            for nid in metas {
                let inert_ancestor = dom.ancestors(nid).into_iter().any(|anc| {
                    dom.with_node(anc, |n| {
                        n.as_element().is_some_and(|name| {
                            matches!(
                                name.local.as_str(),
                                "noscript" | "template" | "svg" | "math"
                            )
                        })
                    })
                    .unwrap_or(false)
                });
                if inert_ancestor {
                    continue;
                }
                let Some((is_refresh, content)) = dom.with_node(nid, |node| {
                    let eq = node
                        .get_attribute("http-equiv")
                        .is_some_and(|v| v.trim().eq_ignore_ascii_case("refresh"));
                    let content = node.get_attribute("content").unwrap_or("").to_string();
                    (eq, content)
                }) else {
                    continue;
                };
                if !is_refresh {
                    continue;
                }
                let Some((delay_secs, Some(raw_target))) = parse_meta_refresh_content(&content)
                else {
                    continue;
                };
                if delay_secs > META_REFRESH_MAX_DELAY_SECS {
                    continue;
                }
                let Ok(resolved) = base_url.join(&raw_target) else {
                    continue;
                };
                if !matches!(resolved.scheme(), "http" | "https" | "file") {
                    continue;
                }
                if resolved.as_str() == current_url {
                    continue;
                }
                if delay_secs > 1.0 {
                    let body = dom.query_selector("body").ok().flatten();
                    let body_chars = body.map_or(0, |b| {
                        visible_chars_bounded(dom, b, META_REFRESH_STUB_MAX_CHARS + 1, None)
                    });
                    if body_chars > META_REFRESH_STUB_MAX_CHARS {
                        continue;
                    }
                }
                return Some((delay_secs, resolved.to_string()));
            }
            None
        })
        .flatten()
    }

    /// Post-commit lifecycle settle governed by [`WaitUntil`].
    pub async fn settle_for_wait_until(
        &mut self,
        wait_until: WaitUntil,
        explicit_wait_ms: Option<u64>,
        tail_budget_ms: u64,
    ) {
        match wait_until {
            WaitUntil::DomContentLoaded => {
                let started = Instant::now();
                let mut hops = 0usize;
                self.drain_pending_readiness_navigations(&mut hops, Some(tail_budget_ms))
                    .await;
                if let Some(wait_ms) = explicit_wait_ms.filter(|&ms| ms > 0) {
                    let rem = tail_budget_ms.saturating_sub(started.elapsed().as_millis() as u64);
                    let wait = wait_ms.min(rem);
                    if wait > 0 {
                        self.settle(wait).await;
                        let rem_after =
                            tail_budget_ms.saturating_sub(started.elapsed().as_millis() as u64);
                        self.drain_pending_readiness_navigations(&mut hops, Some(rem_after))
                            .await;
                    }
                }
            }
            WaitUntil::Load => {
                let started = Instant::now();
                let wait = explicit_wait_ms.unwrap_or(200).max(200).min(tail_budget_ms);
                self.settle(wait).await;
                let mut hops = 0usize;
                let rem = tail_budget_ms.saturating_sub(started.elapsed().as_millis() as u64);
                self.drain_pending_readiness_navigations(&mut hops, Some(rem))
                    .await;
            }
            WaitUntil::DomStable => {
                let floor_ms = explicit_wait_ms.unwrap_or(0);
                self.wait_dom_stable(floor_ms, tail_budget_ms).await;
            }
            WaitUntil::NetworkIdle0 => {
                let floor_ms = explicit_wait_ms.unwrap_or(0);
                self.wait_network_idle(0, floor_ms, tail_budget_ms).await;
            }
            WaitUntil::NetworkIdle2 => {
                let floor_ms = explicit_wait_ms.unwrap_or(0);
                self.wait_network_idle(2, floor_ms, tail_budget_ms).await;
            }
            WaitUntil::Done => {
                if let Some(floor_ms) = explicit_wait_ms {
                    self.settle_content_stable(floor_ms, tail_budget_ms).await;
                } else {
                    let mut hops = 0usize;
                    self.drain_pending_readiness_navigations(&mut hops, Some(tail_budget_ms))
                        .await;
                }
            }
        }
    }

    async fn drain_pending_readiness_navigations(
        &mut self,
        hops: &mut usize,
        max_budget_ms: Option<u64>,
    ) -> bool {
        let started = Instant::now();
        let mut navigated = false;
        while *hops < MAX_READINESS_REDIRECT_HOPS && self.has_pending_navigation() {
            let prev_timeout = self.navigation_timeout_ms;
            if let Some(budget) = max_budget_ms {
                let rem = budget.saturating_sub(started.elapsed().as_millis() as u64);
                if rem == 0 {
                    break;
                }
                self.set_navigation_timeout(Some(rem.max(500)));
            }
            *hops += 1;
            let nav_res = self.process_pending_navigation().await;
            if max_budget_ms.is_some() {
                self.set_navigation_timeout(prev_timeout);
            }
            match nav_res {
                Ok(true) => {
                    navigated = true;
                }
                Ok(false) => break,
                Err(e) => {
                    tracing::warn!("page readiness: replacement navigation failed: {e}");
                    break;
                }
            }
        }
        navigated
    }

    fn probe_readiness_signals(&mut self, text: &str, interval_steady: bool) -> ReadinessSignals {
        let (_, frame_map) = self.collect_frame_map_and_base(true);
        let (router_outlet_empty, main_outlet_empty) = self
            .with_dom(|dom| probe_dom_outlets(dom, &frame_map))
            .unwrap_or((false, false));
        let rt_signals = self
            .js
            .as_mut()
            .map(|js| js.probe_runtime_readiness(SOON_WORK_MS, DELAYED_SHELL_GRACE_MS))
            .unwrap_or_default();
        let pending_dynamic_imports = self
            .js
            .as_ref()
            .is_some_and(|js| js.has_pending_dynamic_imports());
        let now_ms = diting_net::client::epoch_ms();
        let active_scripted_fetch = self
            .scripted_in_flight()
            .iter()
            .any(|f| now_ms.saturating_sub(f.dispatched_at_ms) < IN_FLIGHT_NET_MAX_AGE_MS);
        let pending_module = rt_signals.pending_module || pending_dynamic_imports;
        let in_flight_network =
            active_scripted_fetch || pending_module || rt_signals.pending_iframe_loads;
        let quiet_effective =
            rt_signals.quiet_within_window || (interval_steady && rt_signals.intervals_only);
        let soon_work = pending_module || in_flight_network || !quiet_effective;
        let aria_busy = (soon_work || rt_signals.delayed_oneshot) && self.has_active_aria_busy();
        ReadinessSignals {
            text_bytes: text.len(),
            text_short: rendered_text_is_short(text),
            non_success_status: self
                .document_status()
                .is_some_and(uses_non_success_replacement_wait),
            router_outlet_empty,
            main_outlet_empty: main_outlet_empty || aria_busy,
            pending_module,
            in_flight_network,
            soon_work,
            delayed_oneshot: rt_signals.delayed_oneshot,
            output_grew: false,
            steady_unchanged_slices: 0,
        }
    }

    fn rendered_snapshot_key(&mut self) -> (u64, u64, u64, u64) {
        use std::hash::{Hash, Hasher};
        let dom_epoch = self.dom_epoch();
        #[cfg(feature = "screenshot")]
        let layout_rev = self.layout_rev();
        #[cfg(not(feature = "screenshot"))]
        let layout_rev = 0;
        let dom_layout_epoch = self.with_dom(|d| d.layout_epoch()).unwrap_or(0);
        let (_, frame_map) = self.collect_frame_map_and_base(true);
        let mut frame_entries: Vec<(u32, u32, usize)> = frame_map
            .iter()
            .map(|(fid, emb)| (fid.raw(), emb.doc_node.raw(), emb.base_url.len()))
            .collect();
        frame_entries.sort_unstable();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        frame_entries.hash(&mut hasher);
        (dom_epoch, layout_rev, dom_layout_epoch, hasher.finish())
    }

    async fn wait_for_rendered_output(
        &mut self,
        max_budget: Duration,
        mut extract: impl FnMut(&mut Self) -> String,
    ) -> String {
        let started = Instant::now();
        let mut redirect_hops = 0usize;
        let mut prev_output: Option<String> = None;
        let mut prev_snapshot_key: Option<(u64, u64, u64, u64)> = None;
        let mut unchanged_slices = 0u32;
        loop {
            let rem_nav_ms = max_budget.saturating_sub(started.elapsed()).as_millis() as u64;
            if rem_nav_ms > 0
                && self
                    .drain_pending_readiness_navigations(&mut redirect_hops, Some(rem_nav_ms))
                    .await
            {
                prev_output = None;
                prev_snapshot_key = None;
                unchanged_slices = 0;
            }
            let cur_key = self.rendered_snapshot_key();
            let output_grew = if prev_snapshot_key == Some(cur_key) && prev_output.is_some() {
                if prev_output.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                    unchanged_slices = unchanged_slices.saturating_add(1);
                }
                false
            } else {
                let output = extract(self);
                let grew = prev_output
                    .as_deref()
                    .is_some_and(|prev| output.len() > prev.len());
                if !output.trim().is_empty() && prev_output.as_deref() == Some(output.as_str()) {
                    unchanged_slices = unchanged_slices.saturating_add(1);
                } else {
                    prev_output = Some(output);
                    unchanged_slices = 0;
                }
                prev_snapshot_key = Some(cur_key);
                grew
            };
            let elapsed = started.elapsed();
            if elapsed >= max_budget {
                return prev_output.unwrap_or_default();
            }
            let output_ref = prev_output.as_deref().unwrap_or("");
            let mut signals = self.probe_readiness_signals(output_ref, unchanged_slices >= 2);
            signals.output_grew = output_grew;
            signals.steady_unchanged_slices = unchanged_slices;
            match decide_readiness(signals, elapsed) {
                ReadinessDecision::Ready | ReadinessDecision::GraceExpired => {
                    return prev_output.unwrap_or_default();
                }
                ReadinessDecision::Wait(reason) => {
                    let rem_ms = max_budget.saturating_sub(started.elapsed()).as_millis() as u64;
                    if rem_ms == 0 {
                        return prev_output.unwrap_or_default();
                    }
                    tracing::debug!(
                        reason,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        text_bytes = signals.text_bytes,
                        "page readiness: waiting for rendered output"
                    );
                    self.pump_event_loop_slice(rem_ms.min(250)).await;
                }
            }
        }
    }

    /// Export rendered Markdown once the page readiness state machine settles
    /// (or `max_budget` expires).
    pub async fn wait_for_rendered_markdown(
        &mut self,
        selector: Option<&str>,
        max_budget: Duration,
    ) -> String {
        self.wait_for_rendered_markdown_with_options(
            &super::markdown::RenderedMarkdownOptions {
                selector,
                ..super::markdown::RenderedMarkdownOptions::default()
            },
            max_budget,
        )
        .await
    }

    /// Export rendered Markdown with custom options (`only_main_content`,
    /// `exclude_selectors`, `reference_links`) once the page readiness state
    /// machine settles (or `max_budget` expires).
    ///
    /// Readiness polling uses the lightweight rendered-text walk (zero CSS
    /// cascade per 250ms tick), running the full CSS-styled Markdown export
    /// once after readiness settles so large dynamic DOMs do not pay repeated
    /// full-document style cascades during settlement.
    pub async fn wait_for_rendered_markdown_with_options(
        &mut self,
        opts: &super::markdown::RenderedMarkdownOptions<'_>,
        max_budget: Duration,
    ) -> String {
        let _ = self
            .wait_for_rendered_output(max_budget, |p| p.export_rendered_text(opts.selector))
            .await;
        self.export_rendered_markdown_with_options(opts)
    }

    /// Export rendered plain text once the page readiness state machine settles
    /// (or `max_budget` expires).
    pub async fn wait_for_rendered_text(
        &mut self,
        selector: Option<&str>,
        max_budget: Duration,
    ) -> String {
        self.wait_for_rendered_output(max_budget, |p| p.export_rendered_text(selector))
            .await
    }

    /// Export rendered plain text from the live DOM (including Shadow DOM,
    /// `<slot>` projection, and loaded `<iframe>` subdocuments) without any
    /// site- or framework-specific class/ID selectors.
    pub fn export_rendered_text(&mut self, selector: Option<&str>) -> String {
        let raw = match &mut self.js {
            Some(js) => js.export_rendered_text_raw(selector),
            None => String::new(),
        };
        let _ = Url::parse("about:blank");
        collapse_rendered_whitespace(&raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::BrowserContext;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn meta_refresh_parser_follows_html5_pragma_rules() {
        assert_eq!(
            parse_meta_refresh_content("0;url=https://example.com/next"),
            Some((0.0, Some("https://example.com/next".into())))
        );
        assert_eq!(
            parse_meta_refresh_content("  0.5 , URL = '/landed?x=1' "),
            Some((0.5, Some("/landed?x=1".into())))
        );
        // HTML5 §4.2.5.3: `url=` prefix is optional after `;` or `,`.
        assert_eq!(
            parse_meta_refresh_content("0; /bare-path"),
            Some((0.0, Some("/bare-path".into())))
        );
        // Relative URL starting with `url` but no `=` must not lose `url`.
        assert_eq!(
            parse_meta_refresh_content("0; url-guide.html"),
            Some((0.0, Some("url-guide.html".into())))
        );
        // Bare reload without target URL yields None target.
        assert_eq!(parse_meta_refresh_content("5"), Some((5.0, None)));
        assert_eq!(parse_meta_refresh_content("invalid"), None);
    }

    #[test]
    fn whitespace_and_cjk_short_shell_contracts() {
        let shell = "开发指南".repeat(200);
        assert!(shell.len() > 1_200);
        assert!(shell.chars().count() < 1_200);
        assert!(rendered_text_is_short(&shell));
        assert!(!rendered_text_is_short(&"a".repeat(1_200)));

        let nbsp = collapse_rendered_whitespace(
            "Cascading Style Sheets Level 2 Revision 1 (CSS\u{00a0}2.1) Specification\n",
        );
        assert!(nbsp.contains("(CSS 2.1) Specification"));
        assert!(!nbsp.contains('\u{00a0}'));

        let table = collapse_rendered_whitespace(
            "Company\t Contact\t Country\nAlfreds Futterkiste\t Maria Anders\t Germany\n",
        );
        assert!(table.contains("Company | Contact | Country"));
        assert!(!table.contains('\t'));
    }

    #[test]
    fn readiness_state_machine_covers_all_spa_and_static_transitions() {
        let base = ReadinessSignals {
            text_bytes: 2_000,
            text_short: false,
            non_success_status: false,
            router_outlet_empty: false,
            main_outlet_empty: false,
            pending_module: false,
            in_flight_network: false,
            soon_work: false,
            delayed_oneshot: false,
            output_grew: false,
            steady_unchanged_slices: 0,
        };
        assert_eq!(
            decide_readiness(base, Duration::ZERO),
            ReadinessDecision::Ready
        );

        let mod_hold = ReadinessSignals {
            pending_module: true,
            soon_work: true,
            ..base
        };
        assert_eq!(
            decide_readiness(mod_hold, Duration::from_millis(500)),
            ReadinessDecision::Wait("pending_module")
        );
        assert_eq!(
            decide_readiness(mod_hold, Duration::from_millis(EMPTY_TEXT_GRACE_MS)),
            ReadinessDecision::GraceExpired
        );

        let empty_shell_mod_hold = ReadinessSignals {
            text_bytes: 0,
            text_short: true,
            pending_module: true,
            soon_work: true,
            ..base
        };
        assert_eq!(
            decide_readiness(
                empty_shell_mod_hold,
                Duration::from_millis(MAIN_OUTLET_GRACE_MS)
            ),
            ReadinessDecision::Wait("pending_module")
        );
        assert_eq!(
            decide_readiness(
                empty_shell_mod_hold,
                Duration::from_millis(ROUTE_SHELL_GRACE_MS)
            ),
            ReadinessDecision::GraceExpired
        );

        let main_quiet = ReadinessSignals {
            main_outlet_empty: true,
            ..base
        };
        assert_eq!(
            decide_readiness(main_quiet, Duration::from_millis(7_000)),
            ReadinessDecision::Wait("main_outlet_empty")
        );
        assert_eq!(
            decide_readiness(main_quiet, Duration::from_millis(MAIN_OUTLET_GRACE_MS)),
            ReadinessDecision::GraceExpired
        );
        let main_active = ReadinessSignals {
            soon_work: true,
            ..main_quiet
        };
        assert_eq!(
            decide_readiness(main_active, Duration::from_millis(MAIN_OUTLET_GRACE_MS)),
            ReadinessDecision::Wait("main_outlet_empty")
        );
        assert_eq!(
            decide_readiness(main_active, Duration::from_millis(ROUTE_SHELL_GRACE_MS)),
            ReadinessDecision::GraceExpired
        );

        let short_quiet = ReadinessSignals {
            text_bytes: SHELL_BYTES,
            text_short: true,
            ..base
        };
        assert_eq!(
            decide_readiness(short_quiet, Duration::from_millis(10)),
            ReadinessDecision::Ready
        );

        let title_only = ReadinessSignals {
            text_bytes: 40,
            text_short: true,
            ..base
        };
        assert_eq!(
            decide_readiness(title_only, Duration::from_millis(10)),
            ReadinessDecision::Wait("short_shell")
        );

        let delayed_short = ReadinessSignals {
            text_bytes: 260,
            text_short: true,
            delayed_oneshot: true,
            ..base
        };
        assert_eq!(
            decide_readiness(delayed_short, Duration::from_millis(8_000)),
            ReadinessDecision::Wait("soon_work")
        );

        let non_success_replacement = ReadinessSignals {
            non_success_status: true,
            soon_work: true,
            ..base
        };
        assert_eq!(
            decide_readiness(non_success_replacement, Duration::from_millis(400)),
            ReadinessDecision::Wait("non_success_replacement")
        );
        assert_eq!(
            decide_readiness(
                non_success_replacement,
                Duration::from_millis(NON_SUCCESS_REPLACEMENT_WAIT_MS)
            ),
            ReadinessDecision::Ready
        );
        assert_eq!(
            decide_readiness(delayed_short, Duration::from_millis(DELAYED_SHELL_GRACE_MS)),
            ReadinessDecision::GraceExpired
        );

        let inflight_long = ReadinessSignals {
            in_flight_network: true,
            soon_work: true,
            ..base
        };
        assert_eq!(
            decide_readiness(inflight_long, Duration::from_millis(500)),
            ReadinessDecision::Wait("in_flight_network")
        );
        // Once a full (>= 1200 char) page stays unchanged across 2 ticks with
        // no growth, trailing background fetches do not hold it for 3.5s.
        let inflight_long_steady = ReadinessSignals {
            steady_unchanged_slices: STEADY_FULL_TEXT_SLICES,
            ..inflight_long
        };
        assert_eq!(
            decide_readiness(inflight_long_steady, Duration::from_millis(500)),
            ReadinessDecision::Ready
        );
        // If content is still growing, keep waiting for in-flight network.
        let inflight_long_growing = ReadinessSignals {
            output_grew: true,
            ..inflight_long_steady
        };
        assert_eq!(
            decide_readiness(inflight_long_growing, Duration::from_millis(500)),
            ReadinessDecision::Wait("in_flight_network")
        );

        // Populated short page (>= SHELL_BYTES) with a recurring non-interval
        // heartbeat timer exits once steady for 4 ticks, while tiny shells
        // (< SHELL_BYTES) and delayed oneshots still wait their full grace.
        let short_heartbeat_steady = ReadinessSignals {
            text_bytes: 500,
            text_short: true,
            soon_work: true,
            steady_unchanged_slices: STEADY_SHORT_TEXT_SLICES,
            ..base
        };
        assert_eq!(
            decide_readiness(short_heartbeat_steady, Duration::from_millis(1_000)),
            ReadinessDecision::Ready
        );
        let tiny_shell_steady = ReadinessSignals {
            text_bytes: 80,
            ..short_heartbeat_steady
        };
        assert_eq!(
            decide_readiness(tiny_shell_steady, Duration::from_millis(1_000)),
            ReadinessDecision::Wait("soon_work")
        );
        let delayed_short_steady = ReadinessSignals {
            delayed_oneshot: true,
            ..short_heartbeat_steady
        };
        assert_eq!(
            decide_readiness(delayed_short_steady, Duration::from_millis(1_000)),
            ReadinessDecision::Wait("soon_work")
        );

        let short_inflight_shell = ReadinessSignals {
            text_bytes: 500,
            text_short: true,
            pending_module: true,
            in_flight_network: true,
            soon_work: true,
            ..base
        };
        assert_eq!(
            decide_readiness(
                short_inflight_shell,
                Duration::from_millis(EMPTY_TEXT_GRACE_MS + 1_000)
            ),
            ReadinessDecision::Wait("pending_module")
        );
        assert_eq!(
            decide_readiness(
                short_inflight_shell,
                Duration::from_millis(DELAYED_SHELL_GRACE_MS)
            ),
            ReadinessDecision::GraceExpired
        );

        let short_net_only = ReadinessSignals {
            text_bytes: 500,
            text_short: true,
            in_flight_network: true,
            soon_work: true,
            ..base
        };
        assert_eq!(
            decide_readiness(
                short_net_only,
                Duration::from_millis(EMPTY_TEXT_GRACE_MS + 1_000)
            ),
            ReadinessDecision::Wait("soon_work")
        );
        assert_eq!(
            decide_readiness(
                short_net_only,
                Duration::from_millis(DELAYED_SHELL_GRACE_MS)
            ),
            ReadinessDecision::GraceExpired
        );
        assert_eq!(
            decide_readiness(inflight_long, Duration::from_millis(IN_FLIGHT_NET_GRACE_MS)),
            ReadinessDecision::Ready
        );

        let growing_active = ReadinessSignals {
            output_grew: true,
            soon_work: true,
            ..base
        };
        assert_eq!(
            decide_readiness(growing_active, Duration::from_millis(500)),
            ReadinessDecision::Wait("output_grew")
        );
        assert_eq!(
            decide_readiness(growing_active, Duration::from_millis(EMPTY_TEXT_GRACE_MS)),
            ReadinessDecision::GraceExpired
        );
        let growing_quiet = ReadinessSignals {
            output_grew: true,
            soon_work: false,
            ..base
        };
        assert_eq!(
            decide_readiness(growing_quiet, Duration::from_millis(500)),
            ReadinessDecision::Ready
        );
    }

    #[test]
    fn page_follows_meta_refresh_and_waits_for_delayed_render_and_iframes() {
        let _env_guard = crate::PRIVATE_NET_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1");

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    tokio::spawn(async move {
                        let mut buf = [0u8; 2048];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let body = match path {
                            "/start" => format!(
                                "<!doctype html><html><head>\
                                 <base href=\"http://127.0.0.1:{port}/sub/\">\
                                 <noscript><meta http-equiv=\"refresh\" content=\"0;url=/wrong\"></noscript>\
                                 <meta http-equiv=\"refresh\" content=\"0; target.html\">\
                                 </head><body>Redirecting...</body></html>"
                            ),
                            "/sub/target.html" => format!(
                                "<!doctype html><html><head><title>Landed Title</title></head><body>\
                                 <main id=\"app\">Loading...</main>\
                                 <iframe src=\"http://127.0.0.1:{port}/frame.html\"></iframe>\
                                 <script>\
                                 setTimeout(function() {{\
                                   document.getElementById('app').innerHTML = '<h1>Async Ready Heading</h1><p>' + 'word '.repeat(60) + '</p>';\
                                 }}, 120);\
                                 </script></body></html>"
                            ),
                            "/frame.html" => {
                                "<!doctype html><html><body><p>Embedded Frame Payload</p></body></html>"
                                    .to_string()
                            }
                            _ => "<!doctype html><html><body>not found</body></html>".to_string(),
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            });

            let ctx = Arc::new(BrowserContext::with_options(
                "readiness-test".into(),
                None,
                false,
            ));
            let mut page = Page::new("readiness-page".into(), ctx);
            page.navigate(&format!("http://127.0.0.1:{port}/start"))
                .await
                .expect("meta-refresh navigation should succeed");
            assert_eq!(
                page.url_string(),
                format!("http://127.0.0.1:{port}/sub/target.html")
            );

            let md = page
                .wait_for_rendered_markdown(None, Duration::from_secs(3))
                .await;
            assert!(
                md.contains("# Async Ready Heading") && md.contains("Embedded Frame Payload"),
                "expected settled markdown + iframe content, got: {md}"
            );

            let txt = page.export_rendered_text(None);
            assert!(
                txt.contains("Landed Title")
                    && txt.contains("Async Ready Heading")
                    && txt.contains("Embedded Frame Payload"),
                "expected title + main + iframe in rendered text, got: {txt}"
            );

            server.abort();
        });
    }

    #[test]
    fn classic_script_404_fires_onerror_and_iframe_external_script_reads_current_script_src() {
        let _env_guard = crate::PRIVATE_NET_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1");

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    tokio::spawn(async move {
                        let mut buf = [0u8; 2048];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let (status, ctype, body) = match path {
                            "/page.html" => (
                                "200 OK",
                                "text/html; charset=utf-8",
                                format!(
                                    "<!doctype html><html><body>\
                                     <div id=\"status\">init</div>\
                                     <script src=\"/missing.js\" \
                                       onload=\"document.getElementById('status').textContent='loaded-404'\" \
                                       onerror=\"document.getElementById('status').textContent='errored-404'\"></script>\
                                     <iframe src=\"http://127.0.0.1:{port}/child/frame.html\"></iframe>\
                                     </body></html>"
                                ),
                            ),
                            "/missing.js" => (
                                "404 Not Found",
                                "text/html; charset=utf-8",
                                "<!doctype html><html><body>404 Not Found</body></html>"
                                    .to_string(),
                            ),
                            "/child/frame.html" => (
                                "200 OK",
                                "text/html; charset=utf-8",
                                "<!doctype html><html><body>\
                                 <div id=\"out\">pending</div>\
                                 <script src=\"./bundle.js\"></script>\
                                 </body></html>"
                                    .to_string(),
                            ),
                            "/child/bundle.js" => (
                                "200 OK",
                                "application/javascript; charset=utf-8",
                                "var cs = document.currentScript;\
                                 document.getElementById('out').textContent = cs ? cs.src : 'no-cs';"
                                    .to_string(),
                            ),
                            _ => ("404 Not Found", "text/plain", "not found".to_string()),
                        };
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            });

            let ctx = Arc::new(BrowserContext::with_options(
                "script-iframe-test".into(),
                None,
                false,
            ));
            let mut page = Page::new("script-iframe-page".into(), ctx);
            page.navigate(&format!("http://127.0.0.1:{port}/page.html"))
                .await
                .expect("navigation should succeed");

            let md = page
                .wait_for_rendered_markdown(None, Duration::from_secs(3))
                .await;
            assert!(
                md.contains("errored-404"),
                "expected 404 classic script to fire onerror, got: {md}"
            );
            assert!(
                md.contains(&format!("http://127.0.0.1:{port}/child/bundle.js")),
                "expected iframe external script currentScript.src resolved against iframe URL, got: {md}"
            );

            server.abort();
        });
    }

    #[test]
    fn non_success_js_replacement_and_relative_iframe_query_scheme_settle_cleanly() {
        let _env_guard = crate::PRIVATE_NET_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1");

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    tokio::spawn(async move {
                        let mut buf = [0u8; 2048];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let filler = "Routing fallback intermediate prose ".repeat(40);
                        let (status, ctype, body) = match path {
                            "/spa-404" => (
                                "404 Not Found",
                                "text/html; charset=utf-8",
                                format!(
                                    "<!doctype html><html><body><p>{filler}</p>\
                                     <script>setTimeout(function(){{ window.location.replace('/landed'); }}, 80);</script>\
                                     </body></html>"
                                ),
                            ),
                            "/landed" => (
                                "200 OK",
                                "text/html; charset=utf-8",
                                "<!doctype html><html><body>\
                                 <h1>Destination Reached</h1>\
                                 <iframe src=\"/embed?target=https://example.test/doc\"></iframe>\
                                 </body></html>"
                                    .to_string(),
                            ),
                            "/embed?target=https://example.test/doc" => (
                                "200 OK",
                                "text/html; charset=utf-8",
                                "<!doctype html><html><body><p>Relative Query Scheme Frame</p></body></html>"
                                    .to_string(),
                            ),
                            _ => ("404 Not Found", "text/plain", "not found".to_string()),
                        };
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            });

            let ctx = Arc::new(BrowserContext::with_options(
                "replacement-nav-test".into(),
                None,
                false,
            ));
            let mut page = Page::new("replacement-nav-page".into(), ctx);
            page.navigate(&format!("http://127.0.0.1:{port}/spa-404"))
                .await
                .expect("initial 404 navigation should succeed");

            let md = page
                .wait_for_rendered_markdown(None, Duration::from_secs(4))
                .await;
            assert_eq!(page.document_status(), Some(200));
            assert!(
                md.contains("# Destination Reached"),
                "expected 404 JS replacement navigation to commit /landed, got: {md}"
            );
            assert!(
                md.contains("Relative Query Scheme Frame"),
                "expected relative iframe URL containing '://' in query to resolve against base, got: {md}"
            );

            server.abort();
        });
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn round17_network_idle_domstable_long_timer_multi_main_and_batched_resize_observer() {
        let _net = crate::page::tests::net_test_guard();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    match path {
                        "/api/step1" => {
                            tokio::time::sleep(Duration::from_millis(80)).await;
                            let body = r#"{"next":"/api/step2"}"#;
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                        }
                        "/api/step2" => {
                            tokio::time::sleep(Duration::from_millis(80)).await;
                            let body = r#"{"rows":["RowAlpha","RowBeta","RowGamma"]}"#;
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                        }
                        "/api/longpoll" => {
                            tokio::time::sleep(Duration::from_millis(3_000)).await;
                            let body = r#"{"hold":true}"#;
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                        }
                        "/netidle.html" => {
                            let body = "<!doctype html><html><body>\
                                <div id='ticker'>0</div>\
                                <main hidden></main>\
                                <main id='real-main'><div id='out'>loading</div></main>\
                                <script>\
                                  let t = 0;\
                                  setInterval(() => { document.getElementById('ticker').textContent = String(++t); }, 120);\
                                  fetch('/api/longpoll');\
                                  fetch('/api/step1').then(r => r.json()).then(d => {\
                                    setTimeout(() => {\
                                      fetch(d.next).then(r2 => r2.json()).then(d2 => {\
                                        document.getElementById('out').textContent = d2.rows.join(' ') + ' ' + 'prose '.repeat(30);\
                                      });\
                                    }, 150);\
                                  });\
                                </script></body></html>";
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                        }
                        _ => {
                            let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(resp.as_bytes()).await;
                        }
                    }
                });
            }
        });

        // 1. NetworkIdle2 settles across chained fetches in < 2.2s even while 1
        //    3s long-poll fetch stays open AND a 120ms DOM ticker mutates #ticker;
        //    multi-<main> (`<main hidden>` + populated `#real-main`) exits immediately.
        let mut p_net = crate::page::tests::test_page();
        p_net
            .navigate(&format!("http://127.0.0.1:{port}/netidle.html"))
            .await
            .unwrap();
        let t0 = Instant::now();
        p_net
            .settle_for_wait_until(WaitUntil::NetworkIdle2, None, 8_000)
            .await;
        let net2_elapsed = t0.elapsed();
        let md_net = p_net
            .wait_for_rendered_markdown(None, Duration::from_secs(4))
            .await;
        assert!(
            md_net.contains("RowAlpha RowBeta RowGamma"),
            "NetworkIdle2 must wait for chained fetch inside 500ms quiet window: {md_net}"
        );
        assert!(
            net2_elapsed < Duration::from_millis(2_500),
            "NetworkIdle2 must not wait on 1 single long-poll or 120ms DOM ticker (took {net2_elapsed:?})"
        );

        // 2. DomStable honors a 450ms post-load timer (> 350ms base window) without
        //    taking a bogus 0ms fast-exit, AND ResizeObserver batches deliveries,
        //    preserves 0x0 sizes, cancels sync observe+unobserve, and reactivates
        //    after disconnect().
        let mut p_dom = crate::page::tests::test_page();
        let dom_html = "<!doctype html><html><head><style>\
            #zero-box { display: none; width: 0; height: 0; }\
            #vlist { width: 400px; height: 240px; }\
            .vitem { width: 400px; height: 24px; }\
            </style></head><body>\
            <div id='zero-box'></div>\
            <div id='cancelled'></div>\
            <div id='vlist'></div>\
            <div id='delayed-mount'>pending</div>\
            <script>\
              let batchCalls = 0;\
              let batchLen = 0;\
              let cancelledSeen = false;\
              let zeroSize = null;\
              let reconnectedRows = 0;\
              const list = document.getElementById('vlist');\
              const ro = new ResizeObserver((entries) => {\
                batchCalls++;\
                batchLen += entries.length;\
                for (const e of entries) {\
                  if (e.target.id === 'cancelled') cancelledSeen = true;\
                  if (e.target.id === 'zero-box') zeroSize = [e.contentRect.width, e.contentRect.height];\
                  if (e.target.id === 'vlist' && e.contentRect.height > 0) {\
                    reconnectedRows = Math.floor(e.contentRect.height / 24);\
                  }\
                }\
              });\
              const c = document.getElementById('cancelled');\
              ro.observe(c);\
              ro.unobserve(c);\
              ro.observe(document.getElementById('zero-box'));\
              for (let i = 0; i < 30; i++) {\
                const item = document.createElement('div');\
                item.className = 'vitem';\
                list.appendChild(item);\
                ro.observe(item);\
              }\
              requestAnimationFrame(() => requestAnimationFrame(() => {\
                ro.disconnect();\
                ro.observe(list);\
              }));\
              setTimeout(() => {\
                document.getElementById('delayed-mount').textContent = 'HydratedAfter450ms';\
              }, 450);\
              window.__roStats = () => ({ batchCalls, batchLen, cancelledSeen, zeroSize, reconnectedRows });\
            </script></body></html>";
        p_dom
            .navigate(&format!("data:text/html,{dom_html}"))
            .await
            .unwrap();
        p_dom
            .settle_for_wait_until(WaitUntil::DomStable, None, 5_000)
            .await;

        let stats = p_dom.evaluate("window.__roStats()");
        assert_eq!(
            stats["cancelledSeen"],
            serde_json::json!(false),
            "sync observe+unobserve must not deliver ResizeObserver entry: {stats}"
        );
        assert_eq!(
            stats["zeroSize"],
            serde_json::json!([0, 0]),
            "ResizeObserver must preserve 0x0 geometry instead of fabricating 100x20: {stats}"
        );
        assert_eq!(
            stats["reconnectedRows"],
            serde_json::json!(10),
            "ResizeObserver must reactivate cleanly when observe() is called after disconnect(): {stats}"
        );
        assert!(
            stats["batchCalls"].as_u64().unwrap_or(99) <= 3
                && stats["batchLen"].as_u64().unwrap_or(0) >= 32,
            "31 initial observations + reconnect must be delivered in batched turns: {stats}"
        );
        assert_eq!(
            p_dom
                .evaluate("document.getElementById('delayed-mount').textContent")
                .as_str(),
            Some("HydratedAfter450ms"),
            "DomStable must wait for 450ms post-load timer instead of exiting in 0ms"
        );

        server.abort();
    }

    #[tokio::test]
    async fn round32_dedups_duplicate_classic_script_fetches_and_caches_unchanged_readiness_output()
    {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let script_hits = Arc::new(AtomicUsize::new(0));
        let hits_for_srv = Arc::clone(&script_hits);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let hits = Arc::clone(&hits_for_srv);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (ct, body) = match path {
                        "/dup.js" => {
                            hits.fetch_add(1, Ordering::SeqCst);
                            (
                                "application/javascript",
                                "window.__runs = (window.__runs || 0) + 1;",
                            )
                        }
                        _ => (
                            "text/html; charset=utf-8",
                            "<!doctype html><html><head>\
                             <script src='/dup.js'></script>\
                             <script src='/dup.js'></script>\
                             </head><body><main id='m'><p>Short</p></main>\
                             <script>setTimeout(function(){document.getElementById('m').innerHTML='<p>'+'Hydrated '.repeat(200)+'</p>';}, 350);</script>\
                             </body></html>",
                        ),
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        let ctx = Arc::new(BrowserContext::with_storage_and_network(
            "r32-dedup-cache".into(),
            None,
            false,
            None,
            None,
            true,
            None,
        ));
        let mut page = Page::new("r32-page".into(), ctx);
        page.navigate(&format!("http://127.0.0.1:{port}/"))
            .await
            .unwrap();

        assert_eq!(
            page.evaluate("window.__runs").as_f64(),
            Some(2.0),
            "both duplicate classic <script src> tags must execute in document order"
        );
        assert_eq!(
            script_hits.load(Ordering::SeqCst),
            1,
            "duplicate classic <script src> tags must issue only one wire fetch"
        );

        let extract_calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&extract_calls);
        let out = page
            .wait_for_rendered_output(Duration::from_millis(1_500), move |p| {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                p.export_rendered_markdown(None)
            })
            .await;
        assert!(
            out.contains("Hydrated"),
            "readiness wait must still pick up DOM mutation after timer fires: {out}"
        );
        assert!(
            extract_calls.load(Ordering::SeqCst) <= 3,
            "unchanged snapshot ticks must reuse cached output (got {} calls)",
            extract_calls.load(Ordering::SeqCst)
        );

        server.abort();
    }

    #[tokio::test]
    async fn domstable_waits_for_delayed_oneshot_hydration_on_short_shell() {
        let mut page = crate::page::tests::test_page();
        let html = "<!doctype html><html><body><div id='slot'>Loading...</div>\
            <script>setTimeout(function(){\
              document.getElementById('slot').textContent = 'DelayedHydratedPayload ' + 'x'.repeat(250);\
            }, 1500);</script></body></html>";
        page.navigate(&format!("data:text/html,{html}"))
            .await
            .unwrap();
        page.wait_dom_stable(0, 6_000).await;
        let text = page.export_rendered_text(None);
        assert!(
            text.contains("DelayedHydratedPayload"),
            "wait_dom_stable must hold a short shell for a 1500ms hydration timer, got: {text:?}"
        );
    }
}
