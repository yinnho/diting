//! Search GET wrapper riding the unified engine router (`diting_env::routing` +
//! `diting_net::hedge`) plus search-specific semantic body validation
//! (`body_ok`, CAPTCHA/geo-substitute proxy retry, dual-path challenge cooldown).

use diting::diting_net::hedge::{self, HopPlan};
use url::Url;

use super::obs::{obs_inc, SEARCH_OBS};
use super::validate::{
    challenge_skip_remaining, is_challenge_class, log_rejected_body, looks_like_bing_news_url,
    note_dual_path_challenge, CHALLENGE_PROXY_TIMEOUT_SECS,
};
use super::{
    build_plain_client, classify_rejected_body, proxied_plain_client_timeout, SearchEngineError,
};

pub(crate) const DIRECT_PROBE_TIMEOUT_SECS: u64 = 4;

#[cfg(test)]
pub(crate) use diting::route_table::{
    direct_skip_remaining, note_direct_outcome, DirectFailState, DIRECT_FAILS_CAP,
    DIRECT_FAIL_THRESHOLD, DIRECT_SKIP_SECS,
};

fn err_chain(e: &diting::diting_net::wire::Error) -> String {
    let mut out = e.to_string();
    let mut src = std::error::Error::source(e);
    while let Some(s) = src {
        out.push_str(" <- ");
        out.push_str(&s.to_string());
        src = s.source();
    }
    out
}

fn send_get(
    client: &diting::diting_net::wire::Client,
    url: &str,
    headers: &[(&str, &str)],
) -> impl std::future::Future<
    Output = Result<diting::diting_net::wire::Response, diting::diting_net::wire::Error>,
> {
    let mut req = client.get(url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    req.send()
}

/// Run the transport leg through the unified `diting_net::hedge` planner.
async fn execute_routed_get(
    url: &str,
    host: Option<&str>,
    headers: &[(&str, &str)],
    plain: &diting::diting_net::wire::Client,
    proxied: Option<&diting::diting_net::wire::Client>,
    hop_plan: HopPlan,
) -> Result<(diting::diting_net::wire::Response, bool), SearchEngineError> {
    let (primary_via_proxy, hedge_delay, can_backup) = match hop_plan {
        HopPlan::Single { via_proxy } => (via_proxy && proxied.is_some(), None, false),
        HopPlan::FailoverOnly { primary_via_proxy } => (primary_via_proxy, None, proxied.is_some()),
        HopPlan::Hedge {
            primary_via_proxy,
            hedge_delay,
        } => (primary_via_proxy, Some(hedge_delay), proxied.is_some()),
    };

    if can_backup {
        let prox = proxied.expect("can_backup requires proxied");
        let (primary_c, backup_c) = if primary_via_proxy {
            (prox, plain)
        } else {
            (plain, prox)
        };
        return match hedge::race_or_failover(
            primary_via_proxy,
            hedge_delay,
            send_get(primary_c, url, headers),
            || send_get(backup_c, url, headers),
            hedge::is_failover_worthy,
        )
        .await
        {
            Ok(outcome) => {
                hedge::record_hop_outcome(url, hop_plan, outcome.via_proxy, outcome.ttfb_ms);
                Ok((outcome.value, outcome.via_proxy))
            }
            Err(e) => {
                if let Some(h) = host {
                    if !primary_via_proxy {
                        diting::route_table::note_direct(h, false);
                    } else if e.is_proxy_connect() || e.is_connect() {
                        diting::route_table::note_proxy_fail(h);
                    }
                }
                Err(SearchEngineError::Transient(format!(
                    "dual-path transport failed: {}",
                    err_chain(&e)
                )))
            }
        };
    }

    let client = if primary_via_proxy {
        proxied.unwrap_or(plain)
    } else {
        plain
    };
    send_get(client, url, headers)
        .await
        .map(|r| (r, primary_via_proxy))
        .map_err(|e| {
            if !primary_via_proxy {
                if let Some(h) = host {
                    diting::route_table::note_direct(h, false);
                }
            }
            SearchEngineError::Transient(format!(
                "{}: {}",
                if primary_via_proxy { "proxy" } else { "direct" },
                err_chain(&e)
            ))
        })
}

pub async fn get_direct_first<F>(
    url: &str,
    headers: &[(&str, &str)],
    build_proxied_client: F,
) -> Result<String, SearchEngineError>
where
    F: FnOnce() -> Option<diting::diting_net::wire::Client>,
{
    get_direct_first_if(url, headers, build_proxied_client, |_| true).await
}

pub async fn get_direct_first_if<F>(
    url: &str,
    headers: &[(&str, &str)],
    build_proxied_client: F,
    body_ok: impl Fn(&str) -> bool,
) -> Result<String, SearchEngineError>
where
    F: FnOnce() -> Option<diting::diting_net::wire::Client>,
{
    get_direct_first_with_plain(
        url,
        headers,
        build_plain_client(DIRECT_PROBE_TIMEOUT_SECS),
        build_proxied_client,
        body_ok,
    )
    .await
}

/// Like [`get_direct_first_if`] but uses stock TLS (`ClientTlsProfile::Plain`)
/// without Chrome emulation headers — required by REST APIs like Wikimedia
/// that reject generic browser User-Agent / `sec-ch-ua` headers.
pub async fn get_api_direct_first_if<F>(
    url: &str,
    headers: &[(&str, &str)],
    build_proxied_client: F,
    body_ok: impl Fn(&str) -> bool,
) -> Result<String, SearchEngineError>
where
    F: FnOnce() -> Option<diting::diting_net::wire::Client>,
{
    get_direct_first_with_plain(
        url,
        headers,
        super::build_api_client(DIRECT_PROBE_TIMEOUT_SECS),
        build_proxied_client,
        body_ok,
    )
    .await
}

async fn get_direct_first_with_plain<F>(
    url: &str,
    headers: &[(&str, &str)],
    plain: diting::diting_net::wire::Client,
    build_proxied_client: F,
    body_ok: impl Fn(&str) -> bool,
) -> Result<String, SearchEngineError>
where
    F: FnOnce() -> Option<diting::diting_net::wire::Client>,
{
    let host = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(diting::route_table::normalize_host));

    if let Some(h) = host.as_deref() {
        let rem = challenge_skip_remaining(h, crate::now_secs());
        if rem > 0 {
            return Err(SearchEngineError::Transient(format!(
                "unavailable: recent dual-path challenge/portal on {h}; retry in {rem}s"
            )));
        }
    }

    let proxied = build_proxied_client();
    let hop_plan = hedge::plan_auto_hop(url, true, proxied.is_some());

    let (resp, via_proxy) = execute_routed_get(
        url,
        host.as_deref(),
        headers,
        &plain,
        proxied.as_ref(),
        hop_plan,
    )
    .await?;
    let leg = if via_proxy { "proxy" } else { "direct" };
    let body = super::read_search_text(resp)
        .await
        .map_err(|e| SearchEngineError::Transient(format!("{leg}: {e:?}")))?;

    if body_ok(&body) {
        if !via_proxy {
            if let Some(h) = host.as_deref() {
                diting::route_table::note_direct(h, true);
            }
        }
        return Ok(body);
    }

    let class = classify_rejected_body(&body);
    log_rejected_body(url, leg, &body, class);
    if via_proxy {
        if is_challenge_class(class) {
            if let Some(h) = host.as_deref() {
                note_dual_path_challenge(h);
            }
        }
        if looks_like_bing_news_url(url) {
            obs_inc(&SEARCH_OBS.bing_news_dual_path_fail_total);
        }
        return Err(SearchEngineError::Transient(format!(
            "proxy: body failed validation ({})",
            class.as_str()
        )));
    }

    if let Some(h) = host.as_deref() {
        diting::route_table::note_direct(h, false);
    }
    let last_err = format!("direct: body failed validation ({})", class.as_str());
    let allow_retry = !matches!(hop_plan, HopPlan::Single { via_proxy: false });
    let Some(proxied) = proxied.filter(|_| allow_retry) else {
        return Err(SearchEngineError::Transient(last_err));
    };

    let challenge_fast = is_challenge_class(class) || looks_like_bing_news_url(url);
    let client = if challenge_fast {
        proxied_plain_client_timeout(CHALLENGE_PROXY_TIMEOUT_SECS).unwrap_or(proxied)
    } else {
        proxied
    };
    match send_get(&client, url, headers).await {
        Ok(resp) => match super::read_search_text(resp).await {
            Ok(body) if body_ok(&body) => {
                if let Some(h) = host.as_deref() {
                    diting::route_table::note_proxy_win(h);
                }
                Ok(body)
            }
            Ok(body) => {
                let pclass = classify_rejected_body(&body);
                log_rejected_body(url, "proxy", &body, pclass);
                if is_challenge_class(pclass) {
                    if let Some(h) = host.as_deref() {
                        note_dual_path_challenge(h);
                    }
                }
                if looks_like_bing_news_url(url) {
                    obs_inc(&SEARCH_OBS.bing_news_dual_path_fail_total);
                }
                Err(SearchEngineError::Transient(format!(
                    "proxy: body failed validation too ({}; challenge/portal on both paths)",
                    pclass.as_str()
                )))
            }
            Err(e) => Err(SearchEngineError::Transient(format!(
                "proxy: read body failed: {e:?}"
            ))),
        },
        Err(e) => {
            if challenge_fast {
                if let Some(h) = host.as_deref() {
                    note_dual_path_challenge(h);
                }
                if looks_like_bing_news_url(url) {
                    obs_inc(&SEARCH_OBS.bing_news_dual_path_fail_total);
                }
            }
            Err(SearchEngineError::Transient(format!(
                "direct ({last_err}) + proxy: {}",
                err_chain(&e)
            )))
        }
    }
}
