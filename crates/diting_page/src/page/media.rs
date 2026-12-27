//! Deferred parser-discovered media/image/track subresource loading and
//! blocking body-stylesheet splitting/fetching on the page's real `HttpClient`.
//!
//! Replaces `diting-browser/src/cdp/media_load.rs` so all parser-discovered
//! media and `Page.setDocumentContent` blocking stylesheets ride the page's
//! `SubresourceTransport` (stealth TLS, cookies, proxy, extra headers,
//! `Fetch.enable` interception, and `Network.*` recording).

use std::sync::Arc;
use std::time::Duration;

use diting_net::{NetError, ResourceType, Response};
use tokio::sync::{Semaphore, watch};
use url::Url;

use super::Page;
use super::net::classify_subresource_error;

struct DeferredMediaOutcome {
    url: String,
    rt: ResourceType,
    minted: Option<String>,
    result: Result<Result<Response, NetError>, ()>,
}

pub(super) struct DeferredParserMedia {
    epoch: u64,
    gate: watch::Receiver<Option<Vec<DeferredMediaOutcome>>>,
    cancel_tx: watch::Sender<bool>,
    abort: tokio::task::AbortHandle,
    stopped: bool,
}

impl Drop for DeferredParserMedia {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

/// Resolves once all deferred parser-discovered media/image/track fetches for
/// the current navigation have settled (or been aborted).
#[derive(Clone)]
pub struct ParserMediaGate(watch::Receiver<Option<Vec<DeferredMediaOutcome>>>);

impl ParserMediaGate {
    pub async fn ready(mut self) {
        let _ = self.0.wait_for(|v| v.is_some()).await;
    }
}

/// If `html` contains an external `<link rel="stylesheet" href="http...">`
/// followed by additional markup (a parser-pausing body stylesheet), split it
/// into `(prefix_including_link, resolved_href, tail_html)`.
pub fn split_blocking_body_stylesheet(
    html: &str,
    base_url: &str,
) -> Option<(String, String, String)> {
    let lower = html.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel_idx) = lower[pos..].find("<link") {
        let start = pos + rel_idx;
        let after = lower.as_bytes().get(start + 5).copied();
        if !matches!(after, Some(b' ' | b'\t' | b'\n' | b'\r' | b'/')) {
            pos = start + 5;
            continue;
        }
        let end = start + lower[start..].find('>')? + 1;
        let tag = &html[start..end];
        let tag_lower = &lower[start..end];
        pos = end;
        let is_sheet = extract_attr(tag, tag_lower, "rel").is_some_and(|r| {
            r.split_ascii_whitespace()
                .any(|t| t.eq_ignore_ascii_case("stylesheet"))
        });
        if !is_sheet || tag_lower.contains("disabled") {
            continue;
        }
        let Some(href) = extract_attr(tag, tag_lower, "href") else {
            continue;
        };
        let resolved = if href.starts_with("http://") || href.starts_with("https://") {
            href
        } else {
            Url::parse(base_url)
                .ok()
                .and_then(|b| b.join(&href).ok())
                .filter(|u| matches!(u.scheme(), "http" | "https"))
                .map(|u| u.to_string())?
        };
        let tail = &html[end..];
        let tail_check = tail
            .replace("</body>", "")
            .replace("</BODY>", "")
            .replace("</html>", "")
            .replace("</HTML>", "");
        if tail_check.trim().is_empty() {
            continue;
        }
        return Some((html[..end].to_string(), resolved, tail.to_string()));
    }
    None
}

fn extract_attr(tag: &str, tag_lower: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let idx = tag_lower.find(&needle)?;
    let rest = tag[idx + needle.len()..].trim_start();
    if let Some(q) = rest.as_bytes().first().copied()
        && (q == b'"' || q == b'\'')
    {
        let inner = &rest[1..];
        let end = inner.find(q as char)?;
        return Some(inner[..end].to_string());
    }
    let end = rest
        .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
        .unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

impl Page {
    /// Start asynchronous fetches for all parser-discovered media/image/track
    /// subresources queued in `self.pending_parser_media` using the page's real
    /// `SubresourceTransport` (stealth TLS, cookies, proxy, extra headers, and
    /// `Fetch.enable` interception). Returns `true` if a background batch was
    /// spawned (meaning `load` is deferred until [`Self::finish_deferred_parser_media`]).
    pub fn spawn_pending_parser_media(&mut self) -> bool {
        let items = std::mem::take(&mut self.pending_parser_media);
        if items.is_empty() {
            self.deferred_parser_media = None;
            return false;
        }
        let transport = self.subresource_transport();
        let doc_url = self
            .url
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        let epoch = self.navigation_epoch;
        let has_intercept = self.intercept_tx.is_some();
        let per_request_timeout = if has_intercept {
            Duration::from_secs(30)
        } else {
            Duration::from_secs(4)
        };
        const MAX_CONCURRENT_PARSER_MEDIA: usize = 12;
        const UNINTERCEPTED_BATCH_BUDGET: Duration = Duration::from_secs(4);
        let batch_deadline =
            (!has_intercept).then(|| tokio::time::Instant::now() + UNINTERCEPTED_BATCH_BUDGET);
        let (tx, rx) = watch::channel(None);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_PARSER_MEDIA));
        let handle = tokio::spawn(async move {
            // Brief yield so the navigation reply and DOMContentLoaded reach
            // attached clients before deferred subresource Fetch pauses/events.
            tokio::time::sleep(Duration::from_millis(5)).await;
            let futs = items.into_iter().map(|(url, rt)| {
                let transport = transport.clone();
                let doc_url = doc_url.clone();
                let sem = Arc::clone(&sem);
                let mut cancel_rx = cancel_rx.clone();
                async move {
                    if *cancel_rx.borrow() {
                        return DeferredMediaOutcome {
                            url,
                            rt,
                            minted: None,
                            result: Ok(Err(NetError::Transport {
                                kind: diting_net::NetFailure::Aborted,
                                message: "net::ERR_ABORTED".to_string(),
                            })),
                        };
                    }
                    let _permit = match batch_deadline {
                        Some(dl) => match tokio::time::timeout_at(dl, sem.acquire_owned()).await {
                            Ok(Ok(p)) => Some(p),
                            _ => {
                                return DeferredMediaOutcome {
                                    url,
                                    rt,
                                    minted: None,
                                    result: Err(()),
                                };
                            }
                        },
                        None => sem.acquire_owned().await.ok(),
                    };
                    let req_budget = match batch_deadline {
                        Some(dl) => {
                            let rem = dl.saturating_duration_since(tokio::time::Instant::now());
                            if rem.is_zero() {
                                return DeferredMediaOutcome {
                                    url,
                                    rt,
                                    minted: None,
                                    result: Err(()),
                                };
                            }
                            per_request_timeout.min(rem)
                        }
                        None => per_request_timeout,
                    };
                    let parsed = match Url::parse(&url) {
                        Ok(u) if matches!(u.scheme(), "http" | "https") => u,
                        _ => {
                            return DeferredMediaOutcome {
                                url,
                                rt,
                                minted: None,
                                result: Ok(Err(NetError::Network("InvalidURL".to_string()))),
                            };
                        }
                    };
                    let referrer = (!doc_url.is_empty() && doc_url.starts_with("http"))
                        .then_some(doc_url.as_str());
                    let fetch_fut = tokio::time::timeout(
                        req_budget,
                        transport.fetch_script_with_intercept(&parsed, rt, referrer),
                    );
                    let cancel_wait = async move {
                        let _ = cancel_rx.wait_for(|&c| c).await;
                        if has_intercept {
                            // Give CDP `Page.stopLoading` a brief window to abort paused
                            // Fetch requests so their minted requestIds settle cleanly.
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                    };
                    tokio::select! {
                        res = fetch_fut => match res {
                            Ok((res, minted)) => DeferredMediaOutcome {
                                url,
                                rt,
                                minted,
                                result: Ok(res),
                            },
                            Err(_) => DeferredMediaOutcome {
                                url,
                                rt,
                                minted: None,
                                result: Err(()),
                            },
                        },
                        _ = cancel_wait => DeferredMediaOutcome {
                            url,
                            rt,
                            minted: None,
                            result: Ok(Err(NetError::Transport {
                                kind: diting_net::NetFailure::Aborted,
                                message: "net::ERR_ABORTED".to_string(),
                            })),
                        },
                    }
                }
            });
            let outcomes = futures_util::future::join_all(futs).await;
            let _ = tx.send(Some(outcomes));
        });
        self.deferred_parser_media = Some(DeferredParserMedia {
            epoch,
            gate: rx,
            cancel_tx,
            abort: handle.abort_handle(),
            stopped: false,
        });
        true
    }

    pub fn parser_media_gate(&self) -> Option<ParserMediaGate> {
        self.deferred_parser_media
            .as_ref()
            .map(|d| ParserMediaGate(d.gate.clone()))
    }

    /// Cancel deferred `load` dispatch for in-flight parser media (called by
    /// `Page.stopLoading`). Transition `document.readyState` to `"complete"`
    /// without firing `window` `load`; aborted subresource fetches still record
    /// their `Network.loadingFailed` (`canceled: true`) rows when they settle.
    pub fn stop_deferred_parser_media(&mut self) {
        if let Some(deferred) = self.deferred_parser_media.as_mut() {
            deferred.stopped = true;
            let _ = deferred.cancel_tx.send(true);
        }
        if let Some(js) = self.js.as_mut() {
            js.set_ready_state("complete");
        }
    }

    /// Record settled deferred parser media rows into the page's network log
    /// (and band image cache for 200 images), and unless stopped or superseded
    /// transition `document.readyState` to `"complete"` and dispatch `window`
    /// `load`. Returns `true` when `load` was fired.
    pub fn finish_deferred_parser_media(&mut self) -> bool {
        let Some(mut deferred) = self.deferred_parser_media.take() else {
            return false;
        };
        let Some(outcomes) = deferred.gate.borrow_and_update().as_ref().map(|v| {
            // Re-materialize without requiring Clone on Response by taking via
            // index? Wait — watch::Receiver only gives `&T`. Move via Arc or
            // extract fields directly below.
            v.len()
        }) else {
            self.deferred_parser_media = Some(deferred);
            return false;
        };
        let _ = outcomes;
        if deferred.epoch != self.navigation_epoch {
            return false;
        }
        let stopped = deferred.stopped;
        let snapshot = deferred.gate.borrow();
        let Some(items) = snapshot.as_ref() else {
            return false;
        };
        for item in items {
            let rt_str = item.rt.as_str();
            match &item.result {
                Ok(Ok(resp)) => {
                    let rid = self.record_network_event_with_body(
                        &item.url,
                        "GET",
                        rt_str,
                        resp.status,
                        &resp.headers,
                        &resp.request_headers,
                        &resp.body,
                    );
                    if let Some(ref pre) = item.minted {
                        self.rekey_network_row(&rid, pre);
                    }
                    #[cfg(feature = "screenshot")]
                    if item.rt == ResourceType::Image
                        && resp.status == 200
                        && !resp.body.is_empty()
                        && resp.body.len() <= 8 * 1024 * 1024
                    {
                        self.store_band_image(item.url.clone(), resp.body.clone());
                    }
                }
                Ok(Err(err)) => {
                    let msg = err.to_string();
                    let failure = classify_subresource_error(&msg);
                    let rid =
                        self.record_failed_network_event(&item.url, "GET", rt_str, msg, failure);
                    if let Some(ref pre) = item.minted {
                        self.rekey_network_row(&rid, pre);
                    }
                }
                Err(()) => {
                    self.record_failed_network_event(
                        &item.url,
                        "GET",
                        rt_str,
                        "net::ERR_TIMED_OUT".to_string(),
                        diting_net::NetFailure::TimedOut,
                    );
                }
            }
        }
        drop(snapshot);
        if stopped {
            return false;
        }
        if self.has_pending_iframe_loads() {
            // Iframe subdocuments are still loading; let the iframe-settle path
            // finalize `readyState = "complete"`, `readystatechange`, and `load`
            // once all child iframes complete.
            return false;
        }
        if let Some(js) = self.js.as_mut() {
            let load_wd = js.arm_watchdog(Duration::from_secs(5));
            js.set_ready_state("complete");
            js.dispatch_lifecycle_event(
                diting_js::LifecycleTarget::Document,
                "readystatechange",
                false,
                false,
            );
            js.dispatch_lifecycle_event(diting_js::LifecycleTarget::Window, "load", false, false);
            js.disarm_watchdog(load_wd);
        }
        true
    }

    /// Fetch a parser-blocking body `<link rel="stylesheet">` via the page's
    /// real `SubresourceTransport` (stealth TLS, cookies, proxy, extra headers)
    /// for `Page.setDocumentContent`.
    pub async fn fetch_blocking_stylesheet(&self, stylesheet_url: &str) -> Option<String> {
        let parsed = Url::parse(stylesheet_url).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        let transport = self.subresource_transport();
        match tokio::time::timeout(
            Duration::from_secs(10),
            transport.fetch(&parsed, ResourceType::Stylesheet, None, false),
        )
        .await
        {
            Ok(Ok(resp)) if (200..300).contains(&resp.status) => {
                Some(String::from_utf8_lossy(&resp.body).into_owned())
            }
            _ => None,
        }
    }
}
