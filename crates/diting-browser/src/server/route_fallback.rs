//! Navigation deadlines, starvation bail, and page-level proxy retry helpers
//! for `/fetch`. Per-hop transport routing lives in `diting_env::routing` and
//! `diting_net::hedge`.

use super::browser::inject_cookies;
use crate::browser::Browser;
use crate::FetchRequest;
use anyhow::Result;

pub(super) const FETCH_NAV_TIMEOUT_MS: u64 = diting::env_knobs::DEFAULT_FETCH_NAV_TIMEOUT_MS;
pub(super) const STARVE_BAIL_MS: u64 = 12_000;

/// Resolved navigation ceiling (ms): `DITING_NAV_TIMEOUT_MS` when valid, else 60s.
pub(super) fn fetch_nav_ceiling_ms(env_nav_timeout: Option<&str>) -> u64 {
    diting::env_knobs::parse_nav_timeout_ms(env_nav_timeout).unwrap_or(FETCH_NAV_TIMEOUT_MS)
}

/// Caller-budget-aware navigation ceiling: leaves room for export/settle inside
/// `req_timeout_ms` (`1.5s` for `domcontentloaded`, `6s` for full settle).
pub(super) fn effective_nav_ceiling_ms(
    env_nav_timeout: Option<&str>,
    req_timeout_ms: Option<u64>,
    dcl_only: bool,
) -> u64 {
    let base = fetch_nav_ceiling_ms(env_nav_timeout);
    match req_timeout_ms {
        Some(t) if t > 0 => {
            if dcl_only {
                base.min(t.saturating_sub(1_500).max(5_000))
            } else {
                base.min(t.saturating_sub(6_000).max(8_000))
            }
        }
        _ => base,
    }
}

/// Parse `DITING_STARVE_BAIL_MS` (`0` disables; unparsable keeps default 12s).
pub(super) fn starve_bail_ms(env: Option<&str>) -> u64 {
    env.map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse().ok())
        .unwrap_or(STARVE_BAIL_MS)
}

pub(super) fn note_direct_navigation_outcome(url: &str, was_direct: bool, ok: bool) {
    if was_direct {
        if let Some(host) = diting::route_table::host_of(url) {
            diting::route_table::note_direct(&host, ok);
        }
    }
}

pub(super) fn navigation_uses_direct(url: &str, use_proxy: bool, proxy_configured: bool) -> bool {
    !((use_proxy || crate::config::should_auto_proxy(url)) && proxy_configured)
}

/// Pin every distinct non-`NO_PROXY` host along a redirect chain in `route_table`.
pub(crate) fn note_proxy_hosts<'a>(urls: impl IntoIterator<Item = &'a str>, pending: bool) {
    let mut seen = std::collections::HashSet::new();
    for url in urls {
        let Some(host) = diting::route_table::host_of(url) else {
            continue;
        };
        if diting::routing::is_no_proxy_host(&host) || !seen.insert(host.clone()) {
            continue;
        }
        if pending {
            diting::route_table::note_proxy_pending(&host);
        } else {
            diting::route_table::note_proxy_win(&host);
        }
    }
}

pub(super) const REMOTE_RESOURCE_STATE_JS: &str = r#"(function(){try{var done={};var es=performance.getEntriesByType('resource');for(var i=0;i<es.length;i++){done[es[i].name]=1;}var ps=0,pc=0;var ss=document.querySelectorAll('script[src]');for(var j=0;j<ss.length;j++){if(!done[ss[j].src]){ps++;}}var ls=document.querySelectorAll('link[rel~="stylesheet"][href]');for(var k=0;k<ls.length;k++){if(!done[ls[k].href]){pc++;}}return {pending_scripts:ps,pending_stylesheets:pc};}catch(e){return {pending_scripts:0,pending_stylesheets:0};}})()"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RemoteResourceState {
    pub pending_scripts: u64,
    pub pending_stylesheets: u64,
}

impl RemoteResourceState {
    pub(super) fn quiet(&self) -> bool {
        self.pending_scripts == 0 && self.pending_stylesheets == 0
    }
}

pub(super) async fn remote_resource_state(
    page: &mut crate::page::Page,
) -> Option<RemoteResourceState> {
    for attempt in 0..4 {
        let v = page.evaluate(REMOTE_RESOURCE_STATE_JS);
        let field =
            |name: &str| -> Option<u64> { v.get(name)?.as_f64().map(|n| n.max(0.0) as u64) };
        if let (Some(ps), Some(pc)) = (field("pending_scripts"), field("pending_stylesheets")) {
            return Some(RemoteResourceState {
                pending_scripts: ps,
                pending_stylesheets: pc,
            });
        }
        if attempt < 3 {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
    }
    None
}

pub(super) fn nav_deadline_hit_before_commit(msg: &str) -> bool {
    msg.contains("not yet committed") || msg.contains("document fetch in flight")
}

pub(super) fn remaining_retry_nav_ms(
    started: std::time::Instant,
    req_timeout_ms: Option<u64>,
) -> std::result::Result<Option<u64>, ()> {
    let Some(t) = req_timeout_ms.filter(|&v| v > 0) else {
        return Ok(None);
    };
    let elapsed = started.elapsed().as_millis() as u64;
    let left = t.saturating_sub(elapsed).saturating_sub(2_000);
    if left < 4_000 {
        Err(())
    } else {
        Ok(Some(left))
    }
}

pub(super) async fn proxy_retry_pair(
    req: &FetchRequest,
    cause: &str,
    started: std::time::Instant,
) -> Result<(crate::page::Page, Browser)> {
    let dcl_only = matches!(
        req.wait_until,
        Some(super::FetchWaitUntil::DomContentLoaded)
    );
    let env_nav = diting::env_knobs::nav_timeout_ms_override().map(|ms| ms.to_string());
    let nav_ceiling_ms = match remaining_retry_nav_ms(started, req.timeout_ms) {
        Ok(Some(left)) => fetch_nav_ceiling_ms(env_nav.as_deref()).min(left),
        Ok(None) => effective_nav_ceiling_ms(env_nav.as_deref(), req.timeout_ms, dcl_only),
        Err(()) => {
            return Err(anyhow::anyhow!(
                "{cause}; skipping proxy retry (caller timeout_ms budget exhausted)"
            ));
        }
    };
    let browser2 = super::browser::build_browser_with_jar(
        true,
        &req.url,
        req.tls_fingerprint.as_deref(),
        req.cookies.is_empty(),
    )
    .map_err(|e| anyhow::anyhow!("{cause}; proxy retry failed to start: {e}"))?;
    inject_cookies(&browser2, &req.cookies, &req.url);
    let mut page2 = browser2
        .new_page()
        .await
        .map_err(|e| anyhow::anyhow!("{cause}; proxy retry failed to open a page: {e}"))?;
    page2.inner.set_navigation_timeout(Some(nav_ceiling_ms));
    page2.inner.set_pump_task_watchdog_ms(Some(8_000));
    if req.layout {
        page2
            .inner
            .set_layout_policy(diting::diting_browser::LayoutPolicy::OnDemand);
    }
    if req.disable_css {
        page2.inner.set_disable_css(true);
    }
    if let Some(vp) = req.viewport {
        let (w, h) = vp.clamped_f32();
        page2.set_viewport_override(w, h, false, None);
    }
    let nav_wait = if dcl_only {
        diting::diting_browser::lifecycle::WaitUntil::DomContentLoaded
    } else {
        diting::diting_browser::lifecycle::WaitUntil::Load
    };
    if let Err(e) = page2.goto_with_wait(&req.url, nav_wait).await {
        if !e.to_string().contains("document committed") {
            return Err(anyhow::anyhow!(
                "{cause}; proxy retry failed to navigate: {e}"
            ));
        }
    }
    let landed = page2.url();
    let chain = page2.inner.navigation_record().redirect_chain;
    note_proxy_hosts(
        std::iter::once(req.url.as_str())
            .chain(std::iter::once(landed.as_str()))
            .chain(chain.iter().map(String::as_str)),
        false,
    );
    Ok((page2, browser2))
}

pub(super) async fn wait_for_load_or_deadline(
    page: &mut crate::page::Page,
    until: std::time::Instant,
) {
    while std::time::Instant::now() < until {
        if page.evaluate("document.readyState === 'complete'") == serde_json::Value::Bool(true) {
            match remote_resource_state(page).await {
                Some(state) if state.quiet() => return,
                None => return,
                Some(_) => {}
            }
        }
        let slice_ms = until
            .saturating_duration_since(std::time::Instant::now())
            .as_millis()
            .clamp(1, 250) as u64;
        page.pump_event_loop_slice(slice_ms).await;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        effective_nav_ceiling_ms, fetch_nav_ceiling_ms, nav_deadline_hit_before_commit,
        navigation_uses_direct, remote_resource_state, starve_bail_ms, RemoteResourceState,
    };
    use crate::browser::Browser;

    #[test]
    fn starve_bail_and_nav_ceiling_knobs() {
        assert_eq!(starve_bail_ms(None), 12_000);
        assert_eq!(starve_bail_ms(Some("")), 12_000);
        assert_eq!(starve_bail_ms(Some("0")), 0);
        assert_eq!(starve_bail_ms(Some(" 6000 ")), 6_000);
        assert_eq!(starve_bail_ms(Some("junk")), 12_000);

        assert_eq!(fetch_nav_ceiling_ms(None), 60_000);
        assert_eq!(fetch_nav_ceiling_ms(Some("45000")), 45_000);
        assert_eq!(fetch_nav_ceiling_ms(Some("junk")), 60_000);
        assert_eq!(effective_nav_ceiling_ms(None, Some(15_000), true), 13_500);
        assert_eq!(effective_nav_ceiling_ms(None, Some(15_000), false), 9_000);
    }

    #[test]
    fn resource_state_quiet_checks_scripts_and_stylesheets() {
        let st = |p: u64, c: u64| RemoteResourceState {
            pending_scripts: p,
            pending_stylesheets: c,
        };
        assert!(st(0, 0).quiet());
        assert!(!st(1, 0).quiet());
        assert!(!st(0, 1).quiet());
    }

    #[test]
    fn navigation_route_follows_dynamic_route_table() {
        let host = "rf-learned-proxy.invalid";
        let url = format!("https://{host}/page");
        diting::route_table::note_proxy_win(host);
        assert!(navigation_uses_direct("https://example.com/", false, true));
        assert!(navigation_uses_direct("https://example.com/", true, false));
        assert!(!navigation_uses_direct("https://example.com/", true, true));
        assert!(!navigation_uses_direct(&url, false, true));
        assert!(navigation_uses_direct(&url, false, false));
        diting::route_table::note_route_win(host, false, 20);
    }

    #[test]
    fn nav_deadline_before_commit_matches_only_uncommitted() {
        assert!(nav_deadline_hit_before_commit(
            "navigation exceeded 10000ms deadline (document received, not yet committed)"
        ));
        assert!(nav_deadline_hit_before_commit(
            "navigation exceeded 10000ms deadline (document fetch in flight)"
        ));
        assert!(!nav_deadline_hit_before_commit(
            "navigation exceeded 10000ms deadline (document committed, scripts/settle still running)"
        ));
        assert!(!nav_deadline_hit_before_commit("Connection refused"));
    }

    #[test]
    fn remote_resource_state_reports_pending_elements() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let local = tokio::task::LocalSet::new();
        local.block_on(&rt, async {
            let browser = Browser::builder().stealth(false).build().unwrap();
            let mut page = browser.new_page().await.unwrap();
            let html = "<html><head>\
                        <script src=\"https://a.invalid/1.js\"></script>\
                        <link rel=\"stylesheet\" href=\"https://a.invalid/1.css\">\
                        </head><body>ok</body></html>";
            let _ = page.goto(&format!("data:text/html,{html}")).await;
            let state = remote_resource_state(&mut page)
                .await
                .expect("probe should answer");
            assert_eq!(state.pending_scripts, 1);
            assert_eq!(state.pending_stylesheets, 1);
        });
    }
}
