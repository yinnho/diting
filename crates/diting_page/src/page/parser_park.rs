//! Parser-blocked commit: a CDP navigation whose head holds an external
//! parser-blocking classic script that is still downloading commits the
//! document as the parser would have left it — everything up to that script,
//! no BODY — and parks the rest of the load. The tail of the document is
//! detached from the committed tree and grafted back, and the scripts run,
//! once the script's bytes arrive ([`Page::resume_parked_navigation`]).
//!
//! The split is the end of `navigate_single`: [`NavTail`] carries what the
//! second half needs, so a page that does not park runs it at once through
//! [`Page::finish_navigation`] exactly as before.

use diting_dom::NodeId;
use diting_net::ResourceType;
use url::Url;

use super::load::subresource_allowed;
use super::Page;
use crate::lifecycle::{LifecycleState, WaitUntil};

type GateRx = tokio::sync::watch::Receiver<Option<diting_js::ops::DocumentPreloadOutcome>>;

/// What the second half of a navigation (iframes, parser media, scripts,
/// lifecycle) needs from the first.
pub(super) struct NavTail {
    pub(super) url_str: String,
    pub(super) wait_until: WaitUntil,
    pub(super) nav_deadline: tokio::time::Instant,
    pub(super) t_nav: std::time::Instant,
    pub(super) fetch_ms: u128,
    pub(super) parse_ms: u128,
    pub(super) css_ms: u128,
    pub(super) realm_ms: u128,
    pub(super) sheet_base: Url,
    pub(super) doc_url: Url,
}

/// A navigation committed up to its blocking script.
pub(super) struct ParkedNav {
    gate: GateRx,
    /// Detached document tail, innermost parent first: `(parent, children)`.
    tail_nodes: Vec<(NodeId, Vec<NodeId>)>,
    epoch: u64,
    tail: Box<NavTail>,
}

/// Resolves once the blocking script's bytes (or its failure) are in.
#[derive(Clone)]
pub struct ParserGate(GateRx);

impl ParserGate {
    pub async fn ready(mut self) {
        let _ = self.0.wait_for(|v| v.is_some()).await;
    }
}

struct Found {
    gate: GateRx,
    tail_nodes: Vec<(NodeId, Vec<NodeId>)>,
}

impl Page {
    /// Let the next navigations commit before a parser-blocking script in the
    /// head arrives (the CDP face's `Page.navigate` answers at commit).
    pub fn set_parser_commit(&mut self, on: bool) {
        self.parser_commit = on;
    }

    pub fn has_parked_navigation(&self) -> bool {
        self.parked_nav.is_some()
    }

    pub fn parser_gate(&self) -> Option<ParserGate> {
        self.parked_nav.as_ref().map(|p| ParserGate(p.gate.clone()))
    }

    /// Park the navigation if its head holds an external blocking classic
    /// script whose download is still in flight and there is a tail to hold
    /// back; otherwise hand the tail context back to run at once.
    pub(super) fn park_if_parser_blocked(
        &mut self,
        tail: Box<NavTail>,
    ) -> Result<(), Box<NavTail>> {
        if !self.parser_commit
            || tail.wait_until != WaitUntil::Load
            || self.intercept_tx.is_some()
            || self.preloaded_scripts.is_empty()
        {
            return Err(tail);
        }
        let Some(found) = self.find_blocking_head_script(&tail) else {
            return Err(tail);
        };
        let _ = self.with_dom(|dom| {
            for (_, nodes) in &found.tail_nodes {
                for n in nodes {
                    dom.detach(*n);
                }
            }
        });
        self.parked_nav = Some(ParkedNav {
            gate: found.gate,
            tail_nodes: found.tail_nodes,
            epoch: self.navigation_epoch,
            tail,
        });
        Ok(())
    }

    fn find_blocking_head_script(&self, tail: &NavTail) -> Option<Found> {
        let (full_url, rt, tail_nodes) = self
            .with_dom(|dom| {
                for sid in dom.query_selector_all("script[src]").unwrap_or_default() {
                    let node = dom.get_node(sid)?;
                    let classified = diting_js::module_loader::classify_script_attributes(
                        node.get_attribute("type"),
                        node.get_attribute("language"),
                        node.get_attribute("for"),
                        node.get_attribute("event"),
                    );
                    if classified != "classic"
                        || node.get_attribute("nomodule").is_some()
                        || node.get_attribute("async").is_some()
                        || node.get_attribute("defer").is_some()
                    {
                        continue;
                    }
                    let src = node.get_attribute("src").map(str::trim).unwrap_or("");
                    if src.is_empty() || src.starts_with("data:") {
                        continue;
                    }
                    let in_head = dom
                        .ancestors(sid)
                        .first()
                        .and_then(|p| dom.get_node(*p))
                        .and_then(|p| p.as_element().map(|e| e.local.as_str() == "head"))
                        .unwrap_or(false);
                    if !in_head {
                        return None;
                    }
                    let full_url = if src.starts_with("http://") || src.starts_with("https://") {
                        src.to_string()
                    } else {
                        tail.sheet_base
                            .join(src)
                            .map(|u| u.to_string())
                            .unwrap_or_else(|_| src.to_string())
                    };
                    let rt = ResourceType::for_script(false, node.get_attribute("crossorigin"));
                    let mut tail_nodes = Vec::new();
                    let mut cur = sid;
                    for parent in dom.ancestors(sid) {
                        if parent == dom.document() {
                            break;
                        }
                        let kids = dom.children(parent);
                        if let Some(pos) = kids.iter().position(|k| *k == cur) {
                            let after = kids[pos + 1..].to_vec();
                            if !after.is_empty() {
                                tail_nodes.push((parent, after));
                            }
                        }
                        cur = parent;
                    }
                    return Some((full_url, rt, tail_nodes));
                }
                None
            })
            .flatten()?;
        if tail_nodes.is_empty()
            || !subresource_allowed(Some(&tail.doc_url), &full_url)
            || self.url_blocked(&full_url)
        {
            return None;
        }
        let gate = self.preloaded_scripts.get(&(full_url, rt))?.watch_rx();
        let pending = gate.borrow().is_none();
        pending.then_some(Found { gate, tail_nodes })
    }

    /// The blocking script is in: graft the held-back tail onto the live
    /// document and run the rest of the load. False when nothing was parked
    /// or a newer navigation replaced the document meanwhile.
    pub async fn resume_parked_navigation(&mut self) -> bool {
        let Some(parked) = self.parked_nav.take() else {
            return false;
        };
        if parked.epoch != self.navigation_epoch {
            return false;
        }
        let _ = self.with_dom(|dom| {
            for (parent, nodes) in &parked.tail_nodes {
                for n in nodes {
                    dom.append_child(*parent, *n);
                }
            }
        });
        let _ = self.finish_navigation(parked.tail).await;
        true
    }

    /// The second half of `navigate_single`: iframes, parser media, the
    /// document's scripts, then the lifecycle through `load`/network idle.
    pub(super) async fn finish_navigation(
        &mut self,
        tail: Box<NavTail>,
    ) -> Result<(), super::PageError> {
        let NavTail {
            url_str,
            wait_until,
            nav_deadline,
            t_nav,
            fetch_ms,
            parse_ms,
            css_ms,
            realm_ms,
            sheet_base,
            doc_url,
        } = *tail;
        let t_scripts = std::time::Instant::now();
        let (has_frames, has_shadow) = self
            .js
            .as_ref()
            .and_then(|js| {
                js.with_dom(|dom| {
                    let has_sr = !dom.shadow_roots().is_empty();
                    let mut found_frame = false;
                    if !has_sr {
                        for nid in dom.descendants(dom.document()) {
                            let Some(node) = dom.get_node(nid) else {
                                continue;
                            };
                            let Some(el) = node.as_element() else {
                                continue;
                            };
                            let tag = el.local.as_str();
                            if (tag.eq_ignore_ascii_case("iframe")
                                && (node.get_attribute("src").is_some()
                                    || node.get_attribute("srcdoc").is_some()))
                                || (tag.eq_ignore_ascii_case("frame")
                                    && node.get_attribute("src").is_some())
                            {
                                found_frame = true;
                                break;
                            }
                        }
                    }
                    (found_frame, has_sr)
                })
            })
            .unwrap_or((false, false));
        if has_shadow || has_frames {
            if let Some(js) = &mut self.js {
                let iframe_js = if has_shadow {
                    "(function() { var rq = [document], seen = new Set(), frames = []; while (rq.length && seen.size < 128) { var r = rq.shift(); if (!r || !r.querySelectorAll || seen.has(r)) continue; seen.add(r); var fs = r.querySelectorAll('iframe[src],iframe[srcdoc],frame[src]'); for (var i = 0; i < fs.length; i++) frames.push(fs[i]); var all = r.querySelectorAll('*'); for (var j = 0; j < all.length && j < 4000; j++) { var sr = all[j]._shadowRoot || all[j].shadowRoot; if (sr && !seen.has(sr)) rq.push(sr); } } for (var k = 0; k < frames.length; k++) { var f = frames[k]; if (f.tagName === 'IFRAME' && f.hasAttribute('srcdoc')) { globalThis.__diting_loadIframeSrc(f, 'about:srcdoc'); continue; } var src = f.getAttribute('src'); if (src && src !== 'about:blank') globalThis.__diting_loadIframeSrc(f, src); } })()"
                } else {
                    "(function() { var fs = document.querySelectorAll('iframe[src],iframe[srcdoc],frame[src]'); for (var k = 0; k < fs.length; k++) { var f = fs[k]; if (f.tagName === 'IFRAME' && f.hasAttribute('srcdoc')) { globalThis.__diting_loadIframeSrc(f, 'about:srcdoc'); continue; } var src = f.getAttribute('src'); if (src && src !== 'about:blank') globalThis.__diting_loadIframeSrc(f, src); } })()"
                };
                let _ = js.execute_script("<iframe-load>", iframe_js);
            }
        }

        if self.fetch_parser_media {
            if let Some(items) = self.with_dom(|dom_ref| {
                super::load::collect_parser_media_resources(
                    dom_ref,
                    &sheet_base,
                    &doc_url,
                    &self.blocked_urls,
                )
            }) {
                self.pending_parser_media = items;
            }
        }

        // Spec: DOMContentLoaded fires AFTER parser-blocking scripts run,
        // not before. Skipping execute_scripts() on the DCL path meant
        // every inline <script> in the page was silently dropped: form
        // listeners never registered, frameworks never bootstrapped,
        // page.click() handlers were no-ops. Now scripts run regardless
        // of waitUntil and DCL means "DOM parsed AND scripts executed".
        self.execute_scripts(nav_deadline, wait_until).await;
        let scripts_ms = t_scripts.elapsed().as_micros();

        // One structured line per navigation (DITING_NAV_TIMING). The
        // settled/lifecycle split lives inside `scripts` — the dynamic
        // settle loops run as part of execute_scripts.
        let log_nav_timing = |netidle_ms: u128| {
            if diting_env::env_knobs::nav_timing() {
                tracing::info!(
                    "nav timing [{url_str}]: fetch {}us parse {}us css {}us realm {}us \
                     scripts {}us netidle {}us total {}us",
                    fetch_ms,
                    parse_ms,
                    css_ms,
                    realm_ms,
                    scripts_ms,
                    netidle_ms,
                    t_nav.elapsed().as_micros(),
                );
            }
        };

        self.lifecycle = LifecycleState::DomContentLoaded;

        if wait_until == WaitUntil::DomContentLoaded {
            log_nav_timing(0);
            return Ok(());
        }

        if let Some(js) = &mut self.js {
            if let Some(t) = js.document_title() {
                self.document.set_title(&t);
            }
        }

        self.lifecycle = LifecycleState::Loaded;

        let t_netidle = std::time::Instant::now();
        if matches!(
            wait_until,
            WaitUntil::NetworkIdle0 | WaitUntil::NetworkIdle2
        ) {
            let threshold = match wait_until {
                WaitUntil::NetworkIdle0 => 0,
                WaitUntil::NetworkIdle2 => 2,
                _ => 0,
            };

            // Same hazard as the post-script settle: a synchronous commit can
            // pin the thread past the 5s network-idle deadline. Each pump is
            // bounded per task rather than against the whole idle window, so a
            // slow legitimate commit finishes while one true spin remains cut.
            let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);
            let mut idle_since: Option<tokio::time::Instant> = None;

            loop {
                let active = self.http_client.active_requests();
                let now = tokio::time::Instant::now();

                if active <= threshold {
                    if idle_since.is_none() {
                        idle_since = Some(now);
                    }
                    if now.duration_since(idle_since.unwrap())
                        >= tokio::time::Duration::from_millis(500)
                    {
                        break;
                    }
                } else {
                    idle_since = None;
                }

                if now >= deadline {
                    tracing::debug!(
                        "Network idle timeout reached with {} active requests",
                        active
                    );
                    break;
                }

                if let Some(js) = &mut self.js {
                    let _ = js.run_event_loop_until_idle(50).await;
                } else {
                    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
                }
            }

            self.lifecycle = LifecycleState::NetworkIdle;
        }

        log_nav_timing(t_netidle.elapsed().as_micros());
        Ok(())
    }

    /// Boot parser-discovered subresources (`<img>`, `<audio>`, `<video>`,
    /// `<track>`, `<embed>`, `<object>`, `<svg><image>`, `<input type="image">`)
    /// right after `DOMContentLoaded` only when at least one candidate element
    /// exists in the live DOM (or any shadow root), avoiding both a JS compile
    /// on media-free pages and a 4,000-node `querySelectorAll('*')` scan when no
    /// shadow roots exist.
    pub(super) fn boot_parser_subresources_if_needed(&mut self) {
        let is_http = self
            .url
            .as_ref()
            .is_some_and(|u| matches!(u.scheme(), "http" | "https"));
        if !is_http {
            return;
        }
        let scan_root = |dom: &diting_dom::DomTree, root: diting_dom::NodeId| -> bool {
            for nid in dom.descendants(root) {
                let Some(node) = dom.get_node(nid) else {
                    continue;
                };
                let Some(el) = node.as_element() else {
                    continue;
                };
                let tag = el.local.as_str();
                if tag.eq_ignore_ascii_case("img")
                    || tag.eq_ignore_ascii_case("audio")
                    || tag.eq_ignore_ascii_case("video")
                    || tag.eq_ignore_ascii_case("track")
                    || tag.eq_ignore_ascii_case("embed")
                    || tag.eq_ignore_ascii_case("object")
                    || tag.eq_ignore_ascii_case("image")
                    || (tag.eq_ignore_ascii_case("input")
                        && node
                            .get_attribute("type")
                            .is_some_and(|t| t.trim().eq_ignore_ascii_case("image")))
                {
                    return true;
                }
            }
            false
        };
        let (has_media, has_shadow) = self
            .js
            .as_ref()
            .and_then(|js| {
                js.with_dom(|dom| {
                    let srs = dom.shadow_roots();
                    let has_sr = !srs.is_empty();
                    let mut found = scan_root(dom, dom.document());
                    if !found && has_sr {
                        for sr in srs {
                            if scan_root(dom, sr) {
                                found = true;
                                break;
                            }
                        }
                    }
                    (found, has_sr)
                })
            })
            .unwrap_or((false, false));
        if !has_media {
            return;
        }
        if let Some(js) = &mut self.js {
            js.set_global_i32("__diting_subresNoShadow", if has_shadow { 0 } else { 1 });
            let _ = js.execute_script(
                "<subresource-boot-hook>",
                super::load::PARSER_SUBRESOURCE_BOOT_JS,
            );
        }
    }
}
