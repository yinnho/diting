//! Per-request dual-pool routing and hedged racing for plain [`HttpClient`] hops.

use diting_wire::header::{HeaderMap, HeaderValue};
use diting_wire::{Client, Method};
use url::Url;

use super::{
    shared_pool, tuned_builder, wants_international_language, HttpClient, INTERNATIONAL_LANGUAGE,
};

impl HttpClient {
    pub(super) async fn get_auto_proxy_client_raw(&self) -> Option<&Client> {
        let proxy = diting_env::env_knobs::proxy_from_env()?;
        self.auto_proxy_client
            .get_or_init(|| async move {
                if let Some(shared) = shared_pool::shared_client(
                    shared_pool::Flavor::Proxied(proxy.clone()),
                    self.emulate_chrome,
                ) {
                    return Some(shared);
                }
                let Ok(p) = diting_wire::Proxy::all(&proxy) else {
                    tracing::warn!("auto-proxy URL '{}' is invalid; ignoring", proxy);
                    return None;
                };
                let builder = tuned_builder(self.base_builder()).proxy(p);
                Some(std::sync::Arc::new(
                    builder
                        .build()
                        .expect("failed to build auto-proxy HTTP client"),
                ))
            })
            .await
            .as_ref()
            .map(|a| &**a)
    }

    pub(super) async fn plan_and_clients_for(
        &self,
        url: &Url,
        is_idempotent: bool,
    ) -> (crate::hedge::HopPlan, &Client, Option<&Client>, bool) {
        if self
            .ignore_cert_errors
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            let via_proxy = self.proxy_url.is_some();
            return (
                crate::hedge::HopPlan::Single { via_proxy },
                self.get_insecure_client().await,
                None,
                via_proxy,
            );
        }
        if self.proxy_url.is_some() {
            return (
                crate::hedge::HopPlan::Single { via_proxy: true },
                self.get_client().await,
                None,
                true,
            );
        }
        let auto_proxy = self.get_auto_proxy_client_raw().await;
        let plan = crate::hedge::plan_auto_hop(url.as_str(), is_idempotent, auto_proxy.is_some());
        match plan {
            crate::hedge::HopPlan::Single { via_proxy: true } => match auto_proxy {
                Some(p) => (plan, p, None, true),
                None => (
                    crate::hedge::HopPlan::Single { via_proxy: false },
                    self.get_direct_client().await,
                    None,
                    false,
                ),
            },
            crate::hedge::HopPlan::Single { via_proxy: false } => {
                (plan, self.get_direct_client().await, None, false)
            }
            crate::hedge::HopPlan::FailoverOnly { primary_via_proxy }
            | crate::hedge::HopPlan::Hedge {
                primary_via_proxy, ..
            } => {
                let direct = self.get_direct_client().await;
                match auto_proxy {
                    Some(p) if primary_via_proxy => (plan, p, Some(direct), true),
                    Some(p) => (plan, direct, Some(p), false),
                    None => (
                        crate::hedge::HopPlan::Single { via_proxy: false },
                        direct,
                        None,
                        false,
                    ),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_hedged_plain(
        &self,
        hop_plan: crate::hedge::HopPlan,
        via_proxy: bool,
        req_builder: diting_wire::RequestBuilder,
        backup_client: Option<&Client>,
        backup_headers: Option<HeaderMap>,
        method: &Method,
        current_url: &Url,
    ) -> Result<diting_wire::Response, diting_wire::Error> {
        // Never hedge or fail over non-idempotent methods (e.g. if CDP
        // Fetch.continueRequest rewrote a GET to a POST with a body).
        if !matches!(*method, Method::GET | Method::HEAD) {
            return req_builder.send().await;
        }
        let (Some(backup_client), Some(mut b_headers)) = (backup_client, backup_headers) else {
            return req_builder.send().await;
        };
        let hedge_delay = match hop_plan {
            crate::hedge::HopPlan::Hedge { hedge_delay, .. } => Some(hedge_delay),
            _ => None,
        };
        // Route-following language for the backup leg — but only when the
        // primary's value is the auto-computed one. A caller/CDP-set
        // Accept-Language (extra_headers, intercept Continue) must survive a
        // backup-leg win untouched.
        let primary_auto_lang = if wants_international_language(current_url.as_str(), via_proxy)
            && !self.lang_pinned.load(std::sync::atomic::Ordering::Relaxed)
        {
            INTERNATIONAL_LANGUAGE.to_string()
        } else {
            self.accept_language.read().await.clone()
        };
        let primary_is_auto = b_headers
            .get(diting_wire::header::ACCEPT_LANGUAGE)
            .and_then(|v| v.to_str().ok())
            .is_none_or(|v| v == primary_auto_lang);
        let backup_lang = if wants_international_language(current_url.as_str(), !via_proxy)
            && !self.lang_pinned.load(std::sync::atomic::Ordering::Relaxed)
        {
            INTERNATIONAL_LANGUAGE.to_string()
        } else {
            self.accept_language.read().await.clone()
        };
        if primary_is_auto {
            if let Ok(v) = HeaderValue::from_str(&backup_lang) {
                b_headers.insert(diting_wire::header::ACCEPT_LANGUAGE, v);
            }
        }
        let b_method = method.clone();
        let b_url = current_url.clone();
        let make_backup = || {
            backup_client
                .request(b_method, b_url.as_str())
                .headers(b_headers)
                .send()
        };
        match crate::hedge::race_or_failover(
            via_proxy,
            hedge_delay,
            req_builder.send(),
            make_backup,
            crate::hedge::is_failover_worthy,
        )
        .await
        {
            Ok(outcome) => {
                crate::hedge::record_hop_outcome(
                    current_url.as_str(),
                    hop_plan,
                    outcome.via_proxy,
                    outcome.ttfb_ms,
                );
                Ok(outcome.value)
            }
            Err(e) => {
                if via_proxy && (e.is_proxy_connect() || e.is_connect()) {
                    if let Some(h) = current_url.host_str() {
                        diting_env::route_table::note_proxy_fail(h);
                    }
                }
                Err(e)
            }
        }
    }
}
