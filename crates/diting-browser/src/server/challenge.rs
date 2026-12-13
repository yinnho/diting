//! Challenge ride-out for the acquire paths: Cloudflare Turnstile,
//! ByteDance WAF, Anubis PoW, and generic HTTP 202 / JS-challenge stubs
//! (AWS WAF, EdgeOne, JS cookie-and-reload interstitials).
//!
//! Challenge heuristics here are acquisition-path *shape* detection — not
//! platform business. Site policy stays in `workflow/`.

use anyhow::Result;

/// Check if the current page is a Cloudflare challenge (English or localized).
fn is_cloudflare_challenge(page: &mut crate::page::Page) -> bool {
    let val = page.evaluate(
        "(function(){\
            try {\
                var t = document.title || '';\
                if (t.indexOf('Just a moment') >= 0 || t.indexOf('Attention Required') >= 0 || t.indexOf('请稍候') >= 0) return true;\
                if (typeof window._cf_chl_opt === 'object' && window._cf_chl_opt !== null) return true;\
                if (document.querySelector('iframe[src*=\"challenges.cloudflare.com\"]')) return true;\
                return false;\
            } catch (e) { return false; }\
        })()",
    );
    val.as_bool().unwrap_or(false)
}

/// Drain a JS-queued reload/redirect inside `rem_ms` so post-challenge
/// navigations never outrun the caller's `timeout_ms`. Uses `DomContentLoaded`
/// when `dcl_only` or remaining budget is tight so heavy post-WAF landing pages
/// (IMDb, Amazon, Booking) commit without waiting on hundreds of late chunks.
async fn drain_challenge_nav(page: &mut crate::page::Page, rem_ms: u64, dcl_only: bool) -> bool {
    if rem_ms < 500 {
        return false;
    }
    page.inner.set_navigation_timeout(Some(rem_ms));
    let wait_until = if dcl_only || rem_ms < 7_000 {
        diting::diting_browser::lifecycle::WaitUntil::DomContentLoaded
    } else {
        diting::diting_browser::lifecycle::WaitUntil::Load
    };
    match page.process_pending_navigation_with_wait(wait_until).await {
        Ok(true) => true,
        Ok(false) => false,
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("document committed") {
                tracing::info!("challenge reload committed before deadline; keeping live page");
                true
            } else {
                tracing::warn!("challenge pending navigation failed: {}", msg);
                false
            }
        }
    }
}

/// After goto(), detect and auto-bypass Cloudflare Turnstile challenges
/// within the default 25s budget (used by callers without a request deadline).
pub(crate) async fn maybe_bypass_challenge(page: &mut crate::page::Page) -> Result<()> {
    maybe_bypass_challenge_with_budget(page, 25_000).await
}

/// Budget-bounded Cloudflare challenge ride-out: pumps in short slices, drains
/// any JS/form navigation Cloudflare submits, and watches for `cf_clearance`
/// without ever running past the caller's remaining timeout budget.
pub(super) async fn maybe_bypass_challenge_with_budget(
    page: &mut crate::page::Page,
    budget_ms: u64,
) -> Result<()> {
    if !is_cloudflare_challenge(page) || budget_ms < 800 {
        return Ok(());
    }
    let url = page.url();
    tracing::info!(
        budget_ms,
        "Cloudflare challenge detected at {}, auto-bypassing...",
        url
    );

    const SLICE_MS: u64 = 500;
    let started = std::time::Instant::now();
    let mut cleared_by_cookie = false;
    loop {
        let elapsed = started.elapsed().as_millis() as u64;
        if elapsed >= budget_ms {
            break;
        }
        let step = SLICE_MS.min(budget_ms - elapsed);
        page.settle(step).await;
        let nav_rem = budget_ms.saturating_sub(started.elapsed().as_millis() as u64);
        if drain_challenge_nav(page, nav_rem, false).await {
            let settle_rem = budget_ms
                .saturating_sub(started.elapsed().as_millis() as u64)
                .min(1_500);
            if settle_rem > 0 {
                page.settle(settle_rem).await;
            }
        }
        if !is_cloudflare_challenge(page) {
            tracing::info!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Cloudflare challenge cleared at {}",
                url
            );
            return Ok(());
        }
        if page
            .wait_for_cookie("cf_clearance", std::time::Duration::from_millis(1))
            .await
            .is_ok()
        {
            cleared_by_cookie = true;
            break;
        }
    }

    if cleared_by_cookie {
        tracing::info!("cf_clearance cookie received, re-navigating to {}", url);
        if is_cloudflare_challenge(page) {
            let nav_rem = budget_ms
                .saturating_sub(started.elapsed().as_millis() as u64)
                .max(1_500);
            page.inner.set_navigation_timeout(Some(nav_rem));
            let _ = page.goto(&url).await;
            let settle_rem = budget_ms
                .saturating_sub(started.elapsed().as_millis() as u64)
                .min(2_000);
            if settle_rem > 0 {
                page.settle(settle_rem).await;
            }
        }
    } else {
        tracing::warn!(
            "cf_clearance timeout after {}ms at {}",
            started.elapsed().as_millis(),
            url
        );
    }
    Ok(())
}

/// Check if the current page is a bytedance WAF JS challenge (juejin.cn
/// class): a tiny stub whose `<body onload="readygo()">` brute-forces a
/// SHA256 PoW over 1ms ticks and reloads with a `_wafchallengeid` answer
/// cookie. Signature: a global `readygo` function + almost no visible text
/// (real pages don't define that global; challenge stubs carry no content).
///
/// **Gray / deploy-facing (not platform business):** this is acquisition-path
/// challenge *shape* detection for `/fetch` (and kin) so a PoW interstitial
/// does not look like empty content. It is not a seller/login flow and must
/// not grow into site-specific publish logic — leave WAF ride-out here;
/// site policy stays in `workflow/`. See architecture note: core = generic
/// engine, platform compat → flow.
fn is_byte_waf_challenge(page: &mut crate::page::Page) -> bool {
    let val = page.evaluate(
        "(function() {\
            try {\
                if (!document.body) return false;\
                var text = (document.body.innerText || '').replace(/\\s+/g, '');\
                return text.length < 100 && typeof window.readygo === 'function';\
            } catch (e) { return false; }\
        })()",
    );
    val.as_bool().unwrap_or(false)
}

/// After goto(), ride out the bytedance WAF JS challenge. The challenge
/// solves itself in-page — readygo() sets the answer cookie, then calls
/// location.reload() — but the reload is recorded as a pending JS
/// navigation that nobody in the stateless fetch path drains (sessions
/// have a command-loop pump; do_fetch doesn't), and the PoW ticks need
/// event-loop pumping that the caller's default 0s settle never gives.
/// So: pump, drain the reload, settle the real page.
pub(super) async fn maybe_bypass_byte_waf(page: &mut crate::page::Page) -> Result<()> {
    if !is_byte_waf_challenge(page) {
        return Ok(());
    }
    let url = page.url();
    tracing::info!(
        "byte-WAF challenge detected at {}, waiting for PoW + reload",
        url
    );

    // Pump so readygo's 1ms interval ticks (the PoW is trivially small —
    // observed answers are single/low double digits) and the reload lands
    // in pending_navigation.
    page.settle(2000).await;

    // Drain the JS-initiated reload; the re-navigation runs load events
    // again, this time with the answer cookie attached by the client.
    match page.process_pending_navigation().await {
        Ok(true) => {
            page.settle(1500).await;
        }
        Ok(false) => {
            // No reload recorded — either it fired inside settle's own
            // navigation handling or the solver failed. Re-check below.
        }
        Err(e) => {
            tracing::warn!("byte-WAF reload navigation failed: {}", e);
        }
    }

    if is_byte_waf_challenge(page) {
        tracing::warn!("byte-WAF challenge at {} still present after settle", url);
    }
    Ok(())
}

/// Check if the current page is an Anubis proof-of-work interstitial
/// (TecharoHQ anubis — winehq / kernel.org / fedora-docs class). The
/// challenge HTML carries `script[src*="/.within.website/x/cmd/anubis/"]`
/// plus a `Making sure you're not a bot!` title; both markers vanish the
/// moment the pass-challenge navigation replaces the document, which is
/// exactly the window this ride-out covers. Gray / deploy-facing, same
/// stance as the byte-WAF shape above: acquisition-path detection only.
fn is_anubis_challenge(page: &mut crate::page::Page) -> bool {
    let val = page.evaluate(
        "(function(){\
            try {\
                if (document.querySelector('script[src*=\"/.within.website/x/cmd/anubis/\"]')) return true;\
                return (document.title || '').indexOf(\"Making sure you're not a bot\") >= 0;\
            } catch (e) { return false; }\
        })()",
    );
    val.as_bool().unwrap_or(false)
}

/// The `#status` line of an Anubis interstitial: `Loading…` until
/// make-challenge answers, then `Speed: …kH/s` while the workers race,
/// `Success!` when a nonce lands.
fn anubis_status(page: &mut crate::page::Page) -> String {
    page.evaluate("((document.getElementById('status')||{}).textContent||'').trim()")
        .as_str()
        .unwrap_or("")
        .to_string()
}

/// Ride out an Anubis PoW interstitial. The challenge solves itself
/// in-page (8 workers racing SHA-256 to difficulty 4, ~65k hashes median —
/// ~10s in this engine with an unlucky tail past 20s), then
/// `location.replace()`s to pass-challenge. That navigation lands in
/// `pending_navigation`, and nothing else in the stateless fetch path
/// drains it after the initial goto chain closed — the exact shape the
/// byte-WAF reload had. Pump in slices, drain the navigation when it
/// lands, and bail early when the status never leaves `Loading…` (the
/// module never executed — engine module-referrer bug class), so a dead
/// challenge doesn't burn the full budget.
pub(super) async fn maybe_bypass_anubis(
    page: &mut crate::page::Page,
    budget_ms: u64,
) -> Result<()> {
    if !is_anubis_challenge(page) || budget_ms < 800 {
        return Ok(());
    }
    let url = page.url();
    tracing::info!(
        budget_ms,
        "anubis PoW challenge detected at {}, riding out the proof-of-work",
        url
    );

    const SLICE_MS: u64 = 500;
    let budget_ms = budget_ms.min(22_000);
    // make-challenge through a slow tunnel can take seconds; 8s of a
    // status frozen at the initial value means the module is dead, not slow.
    const LOADING_STALL_MS: u64 = 8_000;
    let started = std::time::Instant::now();
    let mut loading_since: Option<std::time::Instant> = None;
    loop {
        page.settle(SLICE_MS).await;
        // Drain a landed pass-challenge navigation (or any JS navigation
        // the settle woke up); navigation failure keeps the challenge page,
        // which the caller extracts as-is.
        match page.process_pending_navigation().await {
            Ok(true) => {
                // Real document (or SPA route sync): give the landing page
                // a beat before re-testing for a re-challenge below.
                let settle_rem = budget_ms
                    .saturating_sub(started.elapsed().as_millis() as u64)
                    .min(2_000);
                if settle_rem > 0 {
                    page.settle(settle_rem).await;
                }
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!("anubis pass-challenge navigation failed: {}", e);
            }
        }
        if !is_anubis_challenge(page) {
            tracing::info!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                "anubis challenge cleared at {}",
                url
            );
            return Ok(());
        }
        if started.elapsed().as_millis() as u64 >= budget_ms {
            break;
        }
        let status = anubis_status(page);
        if status == "Loading..." {
            let since = *loading_since.get_or_insert_with(std::time::Instant::now);
            if since.elapsed().as_millis() as u64 >= LOADING_STALL_MS {
                tracing::warn!(
                    "anubis status stalled at 'Loading...' for {}ms at {} — module never executed",
                    since.elapsed().as_millis() as u64,
                    url
                );
                return Ok(());
            }
        } else {
            loading_since = None;
        }
    }
    tracing::warn!(
        "anubis challenge at {} still present after {}ms",
        url,
        budget_ms
    );
    Ok(())
}

/// True when the page looks like a generic JS / HTTP 202 WAF challenge stub
/// (AWS WAF `challenge.js` on imdb/amazon/booking, EdgeOne `probe.js`, 503 JS
/// cookie-and-reload interstitials, or tiny 200 reload stubs like mydigit.cn):
/// tiny visible text + `<script>` present + HTTP 202/503 or WAF/reload marker.
fn is_generic_js_challenge(page: &mut crate::page::Page) -> bool {
    let status = page.inner.document_status().unwrap_or(200);
    let probe = page.evaluate(
        "(function(){\
            try {\
                var scripts = document.scripts ? document.scripts.length : 0;\
                if (scripts === 0) return false;\
                var text = (document.body && document.body.innerText || '').replace(/\\s+/g, '');\
                if (text.length >= 150) return false;\
                if (typeof window.AwsWafIntegration !== 'undefined') return true;\
                if (document.querySelector('script[src*=\"awswaf.com\"],script[src*=\"challenge.js\"]')) return true;\
                var title = document.title || '';\
                if (text.length < 80 && (title.indexOf('重载') >= 0 || title.indexOf('Redirect') >= 0 || title.indexOf('Checking') >= 0)) return true;\
                return 'tiny_scripted';\
            } catch (e) { return false; }\
        })()",
    );
    if probe.as_bool() == Some(true) {
        return true;
    }
    probe.as_str() == Some("tiny_scripted") && matches!(status, 202 | 503)
}

/// Ride out generic JS/WAF challenges (HTTP 202 AWS WAF, EdgeOne, 503 cookie
/// challenges) by pumping the event loop in slices, draining any JS-initiated
/// reload/redirect (`pending_navigation`), and reloading once if a WAF token
/// cookie (`aws-waf-token` etc.) lands without triggering an auto-reload.
pub(super) async fn maybe_bypass_generic_js_challenge(
    page: &mut crate::page::Page,
    budget_ms: u64,
    dcl_only: bool,
) -> Result<()> {
    if !is_generic_js_challenge(page) || budget_ms < 800 {
        return Ok(());
    }
    let url = page.url();
    let initial_status = page.inner.document_status();
    let initial_cookie = page
        .evaluate("document.cookie || ''")
        .as_str()
        .unwrap_or("")
        .to_string();
    let cap_ms = budget_ms.min(11_000);
    tracing::info!(
        status = ?initial_status,
        budget_ms = cap_ms,
        "generic JS/WAF challenge detected at {}, riding out...",
        url
    );

    const SLICE_MS: u64 = 400;
    let started = std::time::Instant::now();
    let mut manual_reload_tried = false;
    loop {
        let elapsed = started.elapsed().as_millis() as u64;
        if elapsed >= cap_ms {
            break;
        }
        let step = SLICE_MS.min(cap_ms - elapsed);
        page.settle(step).await;
        let nav_rem = cap_ms.saturating_sub(started.elapsed().as_millis() as u64);
        if drain_challenge_nav(page, nav_rem, dcl_only).await {
            let settle_rem = cap_ms
                .saturating_sub(started.elapsed().as_millis() as u64)
                .min(1_200);
            if settle_rem > 0 {
                page.settle(settle_rem).await;
            }
            if !is_generic_js_challenge(page) {
                tracing::info!(
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    status = ?page.inner.document_status(),
                    "generic JS/WAF challenge cleared via reload at {}",
                    url
                );
                return Ok(());
            }
        }
        if !is_generic_js_challenge(page) {
            tracing::info!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                "generic JS/WAF challenge cleared in-place at {}",
                url
            );
            return Ok(());
        }
        // If a WAF solver minted a token cookie (e.g. `aws-waf-token`) without
        // queueing `location.reload()` yet, re-navigate once after a short beat.
        if !manual_reload_tried && started.elapsed().as_millis() >= 1_200 {
            let now_cookie = page
                .evaluate("document.cookie || ''")
                .as_str()
                .unwrap_or("")
                .to_string();
            let got_token = now_cookie.contains("aws-waf-token=")
                || (now_cookie != initial_cookie && now_cookie.len() > initial_cookie.len() + 12);
            if got_token {
                manual_reload_tried = true;
                let nav_rem = cap_ms.saturating_sub(started.elapsed().as_millis() as u64);
                if nav_rem < 1_000 {
                    break;
                }
                tracing::info!(
                    "generic JS/WAF challenge minted cookie at {}; re-navigating",
                    url
                );
                page.inner.set_navigation_timeout(Some(nav_rem));
                let _ = page.goto(&url).await;
                let settle_rem = cap_ms
                    .saturating_sub(started.elapsed().as_millis() as u64)
                    .min(1_200);
                if settle_rem > 0 {
                    page.settle(settle_rem).await;
                }
                if !is_generic_js_challenge(page) {
                    return Ok(());
                }
            }
        }
    }
    tracing::warn!(
        "generic JS/WAF challenge at {} still present after {}ms",
        url,
        started.elapsed().as_millis()
    );
    Ok(())
}

/// Run all acquisition-path challenge ride-outs within a shared `budget_ms`
/// ceiling (also draining any JS-queued redirect like visitor-cookie bounces).
pub(super) async fn ride_out_challenges(
    page: &mut crate::page::Page,
    budget_ms: u64,
    dcl_only: bool,
) -> Result<()> {
    let started = std::time::Instant::now();
    let rem = || budget_ms.saturating_sub(started.elapsed().as_millis() as u64);

    // First drain any JS-initiated navigation already queued during initial
    // script execution (e.g. visitor-cookie bounces like nga.cn).
    if drain_challenge_nav(page, rem(), dcl_only).await {
        let settle_rem = rem().min(1_200);
        if settle_rem > 0 {
            page.settle(settle_rem).await;
        }
    }

    maybe_bypass_challenge_with_budget(page, rem()).await?;
    if rem() >= 500 {
        maybe_bypass_byte_waf(page).await?;
    }
    if rem() >= 800 {
        maybe_bypass_anubis(page, rem()).await?;
    }
    if rem() >= 800 {
        maybe_bypass_generic_js_challenge(page, rem(), dcl_only).await?;
    }
    Ok(())
}
