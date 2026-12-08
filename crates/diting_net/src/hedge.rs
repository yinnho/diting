//! Hedged dual-path request racing and instant per-request cross-leg failover.
//!
//! Instead of burning 8–12s serially on a dead/throttled direct or proxy leg
//! and tearing down the entire page + V8 isolate, idempotent `GET`/`HEAD`
//! requests can:
//! - **Hedge** on unknown hosts: start the preferred leg at t=0, launch the
//!   backup leg in parallel if response headers haven't arrived within
//!   `DITING_ROUTE_HEDGE_MS` (default 1200ms) or if the primary errors early,
//!   cancel the loser, and cache the winner in `diting_env::route_table`.
//! - **Fail over** on decided hosts: if a connect/TLS/timeout error occurs
//!   before headers arrive, immediately try the alternate leg once and update
//!   `route_table` so subsequent subresources on that host hit the live path.

use std::future::Future;
use std::time::{Duration, Instant};

use diting_env::routing::{proxy_mode, route_hedge_ms, RouteDecision};

/// Result of a hedged or failover-capable send attempt.
#[derive(Debug)]
pub struct RaceOutcome<T> {
    pub value: T,
    pub via_proxy: bool,
    pub ttfb_ms: u32,
    pub switched: bool,
}

/// Strategy for a single request hop when both direct and auto-proxy clients
/// are available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HopPlan {
    /// Use one leg only (explicit proxy, `NO_PROXY`, non-GET/HEAD, or explicit
    /// `ProxyMode::Direct`/`All`).
    Single { via_proxy: bool },
    /// Start preferred leg; only try backup if primary fails with a transport
    /// error before headers.
    FailoverOnly { primary_via_proxy: bool },
    /// Start preferred leg; launch backup concurrently after `hedge_delay` (or
    /// immediately on primary error) and take the first `Ok`.
    Hedge {
        primary_via_proxy: bool,
        hedge_delay: Duration,
    },
}

/// Compute the per-hop execution plan for `url` when `has_auto_proxy` is true
/// and no explicit per-context proxy was forced.
pub fn plan_auto_hop(url: &str, is_idempotent: bool, has_auto_proxy: bool) -> HopPlan {
    plan_auto_hop_with_initiator(url, None, is_idempotent, has_auto_proxy)
}

/// Like [`plan_auto_hop`], additionally honoring subresource egress coherence
/// with `initiator_url` when the initiating document routes via proxy.
pub fn plan_auto_hop_with_initiator(
    url: &str,
    initiator_url: Option<&str>,
    is_idempotent: bool,
    has_auto_proxy: bool,
) -> HopPlan {
    let decision = diting_env::routing::decide_route_with_initiator(url, initiator_url);
    if !has_auto_proxy {
        return HopPlan::Single { via_proxy: false };
    }
    let primary_via_proxy = matches!(
        decision,
        RouteDecision::Proxy | RouteDecision::RacePreferProxy
    );
    if !is_idempotent {
        return HopPlan::Single {
            via_proxy: primary_via_proxy,
        };
    }

    // Never override explicit operator policy (NO_PROXY, ProxyMode::Direct/All,
    // or explicit Direct/Proxy rules in proxy-rules.json).
    let mode = proxy_mode();
    if matches!(
        mode,
        diting_env::routing::ProxyMode::Direct | diting_env::routing::ProxyMode::All
    ) {
        return HopPlan::Single {
            via_proxy: primary_via_proxy,
        };
    }
    if let Ok(parsed) = url::Url::parse(url) {
        if parsed
            .host_str()
            .is_some_and(diting_env::routing::is_no_proxy_host)
        {
            return HopPlan::Single { via_proxy: false };
        }
    }
    if let Some(action) = diting_env::proxy_rules::match_url(url) {
        match action {
            diting_env::proxy_rules::RuleAction::Direct => {
                return HopPlan::Single { via_proxy: false };
            }
            diting_env::proxy_rules::RuleAction::Proxy => {
                return HopPlan::Single { via_proxy: true };
            }
            diting_env::proxy_rules::RuleAction::Race => {}
        }
    }

    let hedge_ms = route_hedge_ms();
    match decision {
        RouteDecision::RacePreferDirect => {
            // A concurrent second GET would consume one-time credentials
            // twice (OAuth `?code=`, magic links, email confirms) and drop the
            // loser's Set-Cookie: such URLs only fail over, never race.
            if hedge_ms > 0 && !looks_single_use(url) {
                HopPlan::Hedge {
                    primary_via_proxy,
                    hedge_delay: Duration::from_millis(hedge_ms),
                }
            } else {
                HopPlan::FailoverOnly { primary_via_proxy }
            }
        }
        RouteDecision::RacePreferProxy => {
            // Under `ProxyMode::Foreign`, keep foreign hosts on the proxy leg
            // unless the proxy actually fails with a transport error before
            // headers: launching a 600ms concurrent direct leg lets nearby
            // domestic CDN edges win with a 40ms 302 `/zh-cn` or `/zh-hans`
            // geo-redirect and sentence `route_table` to Direct.
            HopPlan::FailoverOnly {
                primary_via_proxy: true,
            }
        }
        RouteDecision::Direct => {
            // Known CN hosts or learned direct hosts: stay fast single-leg,
            // only failing over to proxy if direct dies at connect/timeout.
            HopPlan::FailoverOnly {
                primary_via_proxy: false,
            }
        }
        RouteDecision::Proxy => {
            // Known-blocked domains (google/github/youtube) must not bounce
            // onto a blocked direct leg during a brief proxy blip.
            if diting_env::env_knobs::is_known_proxy_domain(url) {
                HopPlan::Single { via_proxy: true }
            } else {
                HopPlan::FailoverOnly {
                    primary_via_proxy: true,
                }
            }
        }
    }
}

/// Preserve egress coherence across HTTP redirect hops of a single request.
///
/// When an earlier hop of the same request already went via proxy (for example
/// `microsoft.com` learned as Proxy redirecting `301 -> www.microsoft.com`),
/// subsequent hops to non-CN, non-`NO_PROXY`, non-direct-rule hosts must stay
/// on the proxy leg instead of dropping back to a direct CN IP and getting
/// geo-redirected on hop 1.
pub fn enforce_redirect_proxy_coherence(
    url: &str,
    plan: HopPlan,
    redirect_via_proxy: bool,
    is_idempotent: bool,
    has_auto_proxy: bool,
) -> HopPlan {
    if !redirect_via_proxy || !has_auto_proxy {
        return plan;
    }
    let already_proxy = matches!(
        plan,
        HopPlan::Single { via_proxy: true }
            | HopPlan::FailoverOnly {
                primary_via_proxy: true
            }
            | HopPlan::Hedge {
                primary_via_proxy: true,
                ..
            }
    );
    if already_proxy {
        return plan;
    }
    if matches!(
        proxy_mode(),
        diting_env::routing::ProxyMode::Direct | diting_env::routing::ProxyMode::All
    ) {
        return plan;
    }
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(host) = parsed.host_str() {
            if diting_env::routing::is_no_proxy_host(host)
                || diting_env::routing::is_cn_direct_host(host)
            {
                return plan;
            }
        }
    }
    if matches!(
        diting_env::proxy_rules::match_url(url),
        Some(diting_env::proxy_rules::RuleAction::Direct)
    ) {
        return plan;
    }
    if is_idempotent {
        HopPlan::FailoverOnly {
            primary_via_proxy: true,
        }
    } else {
        HopPlan::Single { via_proxy: true }
    }
}

/// True when the URL's query carries a parameter that is typically a
/// single-use credential, so the request must not be duplicated by a hedge.
fn looks_single_use(url: &str) -> bool {
    const KEYS: &[&str] = &[
        "code", "token", "ticket", "otp", "nonce", "state", "magic", "confirm", "verify", "auth",
    ];
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    parsed.query_pairs().any(|(k, _)| {
        let k = k.to_ascii_lowercase();
        KEYS.iter()
            .any(|key| k == *key || k.ends_with(&format!("_{key}")))
    })
}

/// True when a `diting_wire::Error` represents a pre-response transport
/// failure where trying the alternate route is safe and useful.
pub fn is_failover_worthy(err: &diting_wire::Error) -> bool {
    err.is_connect() || err.is_proxy_connect() || err.is_timeout() || err.is_connection_reset()
}

/// Record the winning leg into `diting_env::route_table` when a race or
/// failover decided the route.
pub fn record_hop_outcome(url: &str, plan: HopPlan, outcome_via_proxy: bool, ttfb_ms: u32) {
    let should_record = match plan {
        HopPlan::Hedge { .. } => true,
        HopPlan::FailoverOnly { primary_via_proxy } => outcome_via_proxy != primary_via_proxy,
        HopPlan::Single { .. } => false,
    };
    if !should_record {
        return;
    }
    if let Some(host) = diting_env::route_table::host_of(url) {
        tracing::info!(
            %url,
            host = %host,
            winner = if outcome_via_proxy { "proxy" } else { "direct" },
            ttfb_ms,
            "route learned via per-hop hedge/failover"
        );
        diting_env::route_table::note_route_win(&host, outcome_via_proxy, ttfb_ms);
    }
}

/// Execute `primary_fut` with optional concurrent hedging after `hedge_delay`
/// or immediate fallback to `make_backup` on failover-worthy errors.
pub async fn race_or_failover<T, E, F1, F2>(
    primary_via_proxy: bool,
    hedge_delay: Option<Duration>,
    primary_fut: F1,
    make_backup: impl FnOnce() -> F2,
    should_failover: impl Fn(&E) -> bool,
) -> Result<RaceOutcome<T>, E>
where
    F1: Future<Output = Result<T, E>>,
    F2: Future<Output = Result<T, E>>,
{
    let started = Instant::now();
    tokio::pin!(primary_fut);

    let Some(delay) = hedge_delay else {
        return match primary_fut.await {
            Ok(value) => Ok(RaceOutcome {
                value,
                via_proxy: primary_via_proxy,
                ttfb_ms: started.elapsed().as_millis().min(u32::MAX as u128) as u32,
                switched: false,
            }),
            Err(e1) if should_failover(&e1) => {
                let b_started = Instant::now();
                match make_backup().await {
                    Ok(value) => Ok(RaceOutcome {
                        value,
                        via_proxy: !primary_via_proxy,
                        ttfb_ms: b_started.elapsed().as_millis().min(u32::MAX as u128) as u32,
                        switched: true,
                    }),
                    Err(_) => Err(e1),
                }
            }
            Err(e1) => Err(e1),
        };
    };

    // Phase 1: give the primary leg a head-start up to `delay`.
    let primary_early_err = tokio::select! {
        res = &mut primary_fut => match res {
            Ok(value) => {
                return Ok(RaceOutcome {
                    value,
                    via_proxy: primary_via_proxy,
                    ttfb_ms: started.elapsed().as_millis().min(u32::MAX as u128) as u32,
                    switched: false,
                });
            }
            Err(e1) => Some(e1),
        },
        _ = tokio::time::sleep(delay) => None,
    };

    if let Some(e1) = primary_early_err {
        if !should_failover(&e1) {
            return Err(e1);
        }
        let b_started = Instant::now();
        return match make_backup().await {
            Ok(value) => Ok(RaceOutcome {
                value,
                via_proxy: !primary_via_proxy,
                ttfb_ms: b_started.elapsed().as_millis().min(u32::MAX as u128) as u32,
                switched: true,
            }),
            Err(_) => Err(e1),
        };
    }

    // Phase 2: primary stalled past `delay` — launch backup concurrently and
    // take whichever leg produces `Ok` first.
    let b_started = Instant::now();
    let backup_fut = make_backup();
    tokio::pin!(backup_fut);

    tokio::select! {
        res = &mut primary_fut => match res {
            Ok(value) => Ok(RaceOutcome {
                value,
                via_proxy: primary_via_proxy,
                ttfb_ms: started.elapsed().as_millis().min(u32::MAX as u128) as u32,
                switched: false,
            }),
            Err(e1) => match backup_fut.await {
                Ok(value) => Ok(RaceOutcome {
                    value,
                    via_proxy: !primary_via_proxy,
                    ttfb_ms: b_started.elapsed().as_millis().min(u32::MAX as u128) as u32,
                    switched: true,
                }),
                Err(_) => Err(e1),
            },
        },
        res = &mut backup_fut => match res {
            Ok(value) => Ok(RaceOutcome {
                value,
                via_proxy: !primary_via_proxy,
                ttfb_ms: b_started.elapsed().as_millis().min(u32::MAX as u128) as u32,
                switched: true,
            }),
            Err(_) => match primary_fut.await {
                Ok(value) => Ok(RaceOutcome {
                    value,
                    via_proxy: primary_via_proxy,
                    ttfb_ms: started.elapsed().as_millis().min(u32::MAX as u128) as u32,
                    switched: false,
                }),
                Err(e1) => Err(e1),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[test]
    fn single_use_urls_are_detected() {
        assert!(looks_single_use("https://a.example/cb?code=abc&scope=x"));
        assert!(looks_single_use("https://a.example/v?access_token=1"));
        assert!(looks_single_use("https://a.example/l?ticket=ST-1"));
        assert!(!looks_single_use("https://a.example/app.js?v=3"));
        assert!(!looks_single_use("https://a.example/search?q=code"));
    }

    #[tokio::test]
    async fn fast_primary_wins_without_launching_backup() {
        let backup_called = Arc::new(AtomicBool::new(false));
        let flag = backup_called.clone();
        let out = race_or_failover(
            false,
            Some(Duration::from_millis(80)),
            async { Ok::<_, &'static str>("direct-ok") },
            move || {
                flag.store(true, Ordering::SeqCst);
                async { Ok::<_, &'static str>("proxy-ok") }
            },
            |_| true,
        )
        .await
        .unwrap();
        assert_eq!(out.value, "direct-ok");
        assert!(!out.via_proxy);
        assert!(!out.switched);
        assert!(!backup_called.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn stalled_primary_loses_to_hedged_backup() {
        let out = race_or_failover(
            false,
            Some(Duration::from_millis(25)),
            async {
                tokio::time::sleep(Duration::from_millis(500)).await;
                Ok::<_, &'static str>("slow-direct")
            },
            || async {
                tokio::time::sleep(Duration::from_millis(10)).await;
                Ok::<_, &'static str>("fast-proxy")
            },
            |_| true,
        )
        .await
        .unwrap();
        assert_eq!(out.value, "fast-proxy");
        assert!(out.via_proxy);
        assert!(out.switched);
    }

    #[tokio::test]
    async fn early_primary_error_triggers_immediate_backup() {
        let started = Instant::now();
        let out = race_or_failover(
            false,
            Some(Duration::from_secs(5)),
            async { Err::<&'static str, _>("connect-refused") },
            || async { Ok::<_, &'static str>("proxy-rescue") },
            |_| true,
        )
        .await
        .unwrap();
        assert_eq!(out.value, "proxy-rescue");
        assert!(out.via_proxy);
        assert!(out.switched);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "must fail over immediately without waiting for hedge delay"
        );
    }

    #[tokio::test]
    async fn failover_only_switches_on_transport_error() {
        let out = race_or_failover(
            true,
            None,
            async { Err::<&'static str, _>("proxy-502") },
            || async { Ok::<_, &'static str>("direct-rescue") },
            |_| true,
        )
        .await
        .unwrap();
        assert_eq!(out.value, "direct-rescue");
        assert!(!out.via_proxy);
        assert!(out.switched);
    }

    #[test]
    fn plan_auto_hop_keeps_subresources_coherent_with_proxied_initiator() {
        let plan = plan_auto_hop_with_initiator(
            "https://cdn-unknown.example.org/chunk.js",
            Some("https://gemini.google.com/"),
            true,
            true,
        );
        assert_eq!(
            plan,
            HopPlan::FailoverOnly {
                primary_via_proxy: true
            }
        );
        let cn_plan = plan_auto_hop_with_initiator(
            "https://g.alicdn.com/chunk.js",
            Some("https://gemini.google.com/"),
            true,
            true,
        );
        assert_eq!(
            cn_plan,
            HopPlan::FailoverOnly {
                primary_via_proxy: false
            }
        );
    }

    #[test]
    fn redirect_proxy_coherence_keeps_subsequent_foreign_hops_on_proxy() {
        let direct_plan = HopPlan::FailoverOnly {
            primary_via_proxy: false,
        };
        assert_eq!(
            enforce_redirect_proxy_coherence(
                "https://www.microsoft.com/",
                direct_plan,
                true,
                true,
                true,
            ),
            HopPlan::FailoverOnly {
                primary_via_proxy: true,
            }
        );
        assert_eq!(
            enforce_redirect_proxy_coherence(
                "https://www.microsoft.com/api",
                HopPlan::Single { via_proxy: false },
                true,
                false,
                true,
            ),
            HopPlan::Single { via_proxy: true }
        );
        // CN domestic and loopback/NO_PROXY targets stay direct.
        assert_eq!(
            enforce_redirect_proxy_coherence(
                "https://www.baidu.com/",
                direct_plan,
                true,
                true,
                true,
            ),
            direct_plan
        );
        assert_eq!(
            enforce_redirect_proxy_coherence(
                "http://127.0.0.1:8080/next",
                HopPlan::Single { via_proxy: false },
                true,
                true,
                true,
            ),
            HopPlan::Single { via_proxy: false }
        );
        // Without a prior proxied hop, the original plan is untouched.
        assert_eq!(
            enforce_redirect_proxy_coherence(
                "https://www.microsoft.com/",
                direct_plan,
                false,
                true,
                true,
            ),
            direct_plan
        );
    }
}
