//! Page readiness state machine, HTML `<meta http-equiv="refresh">` parsing,
//! `WaitUntil` post-commit settlement, and clean rendered-text export.
//!
//! Centralizes lifecycle and readiness logic inside `diting_page::Page` (R4:
//! single owner per runtime concern) so product faces never reach into
//! `JsRuntime` internals (`__MT_STATE`, `__diting_settle_quiet`) or carry
//! site/framework class-name scrapers.

use std::time::{Duration, Instant};

use diting_dom::{DomTree, NodeData, NodeId};
use url::Url;

use crate::lifecycle::WaitUntil;

use super::navigate::escape_for_js_template_literal;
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
    if rest.len() >= 3 && rest[..3].eq_ignore_ascii_case("url") {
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
        } else if self.text_short && self.delayed_oneshot {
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
        return ReadinessDecision::Wait("in_flight_network");
    }
    if signals.non_success_status
        && (signals.soon_work || signals.delayed_oneshot)
        && elapsed < Duration::from_millis(NON_SUCCESS_REPLACEMENT_WAIT_MS)
    {
        return ReadinessDecision::Wait("non_success_replacement");
    }
    if !signals.text_short {
        return ReadinessDecision::Ready;
    }
    if signals.text_bytes >= SHELL_BYTES
        && !signals.soon_work
        && !signals.delayed_oneshot
        && !signals.unfilled()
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
/// (including Shadow DOM and `<slot>` projections), stopping immediately once
/// `limit` non-whitespace characters have been observed.
fn visible_chars_bounded(dom: &DomTree, root: NodeId, limit: usize) -> usize {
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

fn probe_dom_outlets(dom: &DomTree) -> (bool, bool) {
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

    let main_el = dom.query_selector("main, [role=\"main\"]").ok().flatten();
    let main_outlet_empty = main_el.is_some_and(|m| {
        visible_chars_bounded(dom, m, MAIN_OUTLET_MIN_CHARS) < MAIN_OUTLET_MIN_CHARS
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

const RENDERED_BODY_AND_FRAMES_TEXT_JS: &str = r#"(function(){
function veilText(root){
  var out=[];
  function walk(n){
    if(!n)return;
    if(n.nodeType===3){out.push(n.data||'');return;}
    if(n.nodeType!==1)return;
    var tag=(n.tagName||'').toLowerCase();
    if(tag==='script'||tag==='style'||tag==='noscript'||tag==='template'||tag==='svg')return;
    if(n.hasAttribute('hidden')&&(n.getAttribute('hidden')||'').toLowerCase()!=='until-found')return;
    if(tag==='dialog'&&!n.hasAttribute('open'))return;
    if(n.hasAttribute('popover'))return;
    var ah=n.getAttribute('aria-hidden');
    if(ah&&ah.toLowerCase()==='true')return;
    var cs=window.getComputedStyle?window.getComputedStyle(n):null;
    if(cs&&cs.display==='none')return;
    var blk=cs?cs.display!=='inline':true;
    if(blk)out.push('\n');
    for(var c=n.firstChild;c;c=c.nextSibling)walk(c);
    if(blk)out.push('\n');
  }
  walk(root);
  return out.join('');
}
var b=document.body?document.body.innerText:'';
function collectFrames(root){
  var out=[],rq=[root],seen=new Set();
  while(rq.length&&seen.size<64){
    var r=rq.shift();
    if(!r||!r.querySelectorAll||seen.has(r))continue;
    seen.add(r);
    try{
      var fs=r.querySelectorAll('iframe, frame');
      for(var i=0;i<fs.length;i++)out.push(fs[i]);
      var all=r.querySelectorAll('*');
      for(var j=0;j<all.length&&j<3000;j++){
        var sr=all[j]._shadowRoot||all[j].shadowRoot;
        if(sr&&!seen.has(sr))rq.push(sr);
      }
    }catch(e){}
  }
  return out;
}
function addFrames(doc,depth){
  if(!doc||depth>3)return;
  var frames=collectFrames(doc);
  var n=frames.length<16?frames.length:16;
  for(var i=0;i<n;i++){
    var child=null;
    try{child=frames[i]._iframeDoc;}catch(e){}
    if(!child)continue;
    if(child.body){
      var a=child.body.innerText||'';
      var probe=a.trim().slice(0,80);
      if(probe&&b.indexOf(probe)<0)b+='\n'+a;
    }
    addFrames(child,depth+1);
  }
}
addFrames(document,0);
var landmarks=document.querySelectorAll('main, article');
var lm=landmarks.length<4?landmarks.length:4;
for(var j=0;j<lm;j++){
  var lt=landmarks[j].innerText||'';
  if(!lt.trim()&&window.getComputedStyle){
    var lcs=window.getComputedStyle(landmarks[j]);
    if(lcs&&lcs.display!=='none'&&lcs.visibility==='hidden')lt=veilText(landmarks[j]);
  }
  var lprobe=lt.trim().slice(0,80);
  if(lprobe&&b.indexOf(lprobe)<0)b+='\n'+lt;
}
if(b.replace(/\s+/g,' ').trim().length<200&&document.body&&window.getComputedStyle){
  var blocks=document.body.querySelectorAll('div, section, main, article');
  var bm=blocks.length<16?blocks.length:16;
  for(var k=0;k<bm;k++){
    var el=blocks[k];
    if(el.closest&&el.closest('nav, header, footer, aside, [role="navigation"], [role="menu"], [role="tooltip"]'))continue;
    var bcs=window.getComputedStyle(el);
    if(!bcs||bcs.display==='none'||bcs.visibility!=='hidden')continue;
    var vt=veilText(el);
    var vprobe=vt.trim().slice(0,80);
    if(vprobe&&b.indexOf(vprobe)<0)b+='\n'+vt;
  }
}
var title=(document.title||'').trim();
if(title&&b.indexOf(title)<0)b=title+'\n'+b;
return b;
})()"#;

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
                        visible_chars_bounded(dom, b, META_REFRESH_STUB_MAX_CHARS + 1)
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
            WaitUntil::DomContentLoaded => {}
            WaitUntil::Load => {
                self.settle(200).await;
                let mut hops = 0usize;
                self.drain_pending_readiness_navigations(&mut hops).await;
            }
            WaitUntil::DomStable | WaitUntil::NetworkIdle0 | WaitUntil::NetworkIdle2 => {
                let floor_ms = explicit_wait_ms.unwrap_or(0);
                self.wait_dom_stable(floor_ms, tail_budget_ms).await;
            }
            WaitUntil::Done => {
                if let Some(floor_ms) = explicit_wait_ms {
                    self.settle_content_stable(floor_ms, tail_budget_ms).await;
                } else {
                    let mut hops = 0usize;
                    self.drain_pending_readiness_navigations(&mut hops).await;
                }
            }
        }
    }

    async fn drain_pending_readiness_navigations(&mut self, hops: &mut usize) -> bool {
        let mut navigated = false;
        while *hops < MAX_READINESS_REDIRECT_HOPS && self.has_pending_navigation() {
            *hops += 1;
            match self.process_pending_navigation().await {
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

    fn probe_readiness_signals(&mut self, text: &str) -> ReadinessSignals {
        let (router_outlet_empty, main_outlet_empty) =
            self.with_dom(probe_dom_outlets).unwrap_or((false, false));
        let rt_signals = self
            .js
            .as_mut()
            .map(|js| js.probe_runtime_readiness(SOON_WORK_MS, DELAYED_SHELL_GRACE_MS))
            .unwrap_or_default();
        let now_ms = diting_net::client::epoch_ms();
        let active_scripted_fetch = self
            .scripted_in_flight()
            .iter()
            .any(|f| now_ms.saturating_sub(f.dispatched_at_ms) < IN_FLIGHT_NET_MAX_AGE_MS);
        let in_flight_network =
            active_scripted_fetch || rt_signals.pending_module || rt_signals.pending_iframe_loads;
        ReadinessSignals {
            text_bytes: text.len(),
            text_short: rendered_text_is_short(text),
            non_success_status: self
                .document_status()
                .is_some_and(uses_non_success_replacement_wait),
            router_outlet_empty,
            main_outlet_empty,
            pending_module: rt_signals.pending_module,
            in_flight_network,
            soon_work: rt_signals.pending_module
                || in_flight_network
                || !rt_signals.quiet_within_window,
            delayed_oneshot: rt_signals.delayed_oneshot,
        }
    }

    async fn wait_for_rendered_output(
        &mut self,
        max_budget: Duration,
        mut extract: impl FnMut(&mut Self) -> String,
    ) -> String {
        let started = Instant::now();
        let mut redirect_hops = 0usize;
        loop {
            if started.elapsed() < max_budget {
                self.drain_pending_readiness_navigations(&mut redirect_hops)
                    .await;
            }
            let output = extract(self);
            let elapsed = started.elapsed();
            if elapsed >= max_budget {
                return output;
            }
            let signals = self.probe_readiness_signals(&output);
            match decide_readiness(signals, elapsed) {
                ReadinessDecision::Ready | ReadinessDecision::GraceExpired => return output,
                ReadinessDecision::Wait(reason) => {
                    let rem_ms = max_budget.saturating_sub(started.elapsed()).as_millis() as u64;
                    if rem_ms == 0 {
                        return output;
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
        self.wait_for_rendered_output(max_budget, |p| p.export_rendered_markdown(selector))
            .await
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
        let js_expr = match selector {
            Some(sel) => {
                let escaped = escape_for_js_template_literal(sel);
                format!(
                    "(function(){{var el=document.querySelector(`{escaped}`);return el?el.innerText:'';}})()"
                )
            }
            None => RENDERED_BODY_AND_FRAMES_TEXT_JS.to_string(),
        };
        let raw = self.evaluate(&js_expr).as_str().unwrap_or("").to_string();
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
        assert_eq!(
            decide_readiness(inflight_long, Duration::from_millis(IN_FLIGHT_NET_GRACE_MS)),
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
}
