//! Local CAPTCHA detection and structured event reporting.
//!
//! Two-layer native defense:
//! 1. Environment layer — TLS fingerprint + proxy (handled by wreq/stealth)
//! 2. Detection & human-escalation layer — classify CAPTCHA walls and surface
//!    structured `CaptchaEvent` diagnostics in `/fetch` and `/search` responses
//!    so callers can back off or escalate to `/live` takeover.

use serde::{Deserialize, Serialize};

/// Type of CAPTCHA encountered.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CaptchaType {
    CloudflareTurnstile,
    RecaptchaV2,
    RecaptchaV3,
    Hcaptcha,
    SliderCaptcha,
    AkamaiChallenge,
    #[default]
    Unknown,
}

/// A CAPTCHA event reported in an API response.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CaptchaEvent {
    /// Engine name ("baidu", "google", etc.). Empty for /fetch.
    pub engine: String,
    /// What kind of CAPTCHA was detected.
    pub captcha_type: CaptchaType,
    /// The URL that triggered the CAPTCHA.
    pub url: String,
    /// Wall-clock time the CAPTCHA was detected (unix seconds) — so a
    /// log of events can answer "when did the wall go up" without
    /// guessing from request timestamps (v0.3.2 Windows report).
    pub detected_at: u64,
    /// Consecutive CAPTCHA hits for this engine — the backoff-ladder
    /// step driving the suspension duration (1 → 5 min, 2 → 10 min, …).
    /// Always 1 on the /fetch path (no per-engine ladder there).
    pub hit_count: u32,
    /// Preserved for JSON wire compatibility (`false`; external third-party
    /// HTTP CAPTCHA solving without page token injection was retired).
    #[serde(default)]
    pub auto_solve_attempted: bool,
    /// Preserved for JSON wire compatibility (`false`).
    #[serde(default)]
    pub auto_solve_succeeded: bool,
}

/// Detect Akamai Bot Manager's `sec-if-cpt` interstitial challenge markup.
///
/// Akamai frequently serves this hidden container (`id="sec-if-cpt-container"`
/// or `id="sec-cpt-if"`) with HTTP 200 (or after a 301/302 redirect) alongside
/// short boilerplate ("Powered and protected by Akamai / Privacy"), so
/// status-code and length-only heuristics miss it.
pub fn is_akamai_sec_cpt_html(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.contains(r#"id="sec-if-cpt-container""#)
        || lower.contains("id='sec-if-cpt-container'")
        || lower.contains(r#"id="sec-cpt-if""#)
        || lower.contains("id='sec-cpt-if'")
}

/// Detect CAPTCHA type from a URL and optional HTML body.
pub fn detect_captcha_type(url: &str, html: Option<&str>) -> Option<CaptchaType> {
    // URL-based detection
    if url.contains("sorry.google.com") || url.contains("/sorry/") {
        return Some(CaptchaType::RecaptchaV2);
    }
    if url.contains("/antispider") || url.contains("wappass.baidu.com") {
        return Some(CaptchaType::SliderCaptcha);
    }
    // Ali/Taobao risk control — shared with har/verdict
    // (`risk_markers::ali_url_looks_walled`: punish hosts, TMD path, x5sec).
    if crate::risk_markers::ali_url_looks_walled(url) {
        return Some(CaptchaType::SliderCaptcha);
    }
    if url.contains("challenge-platform") || url.contains("challenges.cloudflare.com") {
        return Some(CaptchaType::CloudflareTurnstile);
    }

    // HTML-based detection
    if let Some(html) = html {
        if html.contains("g-recaptcha") || html.contains("data-sitekey") {
            return Some(CaptchaType::RecaptchaV2);
        }
        if html.contains("h-captcha") || html.contains("hcaptcha.com") {
            return Some(CaptchaType::Hcaptcha);
        }
        if html.contains("challenges.cloudflare.com") || html.contains("cf-turnstile") {
            return Some(CaptchaType::CloudflareTurnstile);
        }
        if is_akamai_sec_cpt_html(html) {
            return Some(CaptchaType::AkamaiChallenge);
        }
        // Google "unusual traffic" page
        if html.contains("unusual traffic") || html.contains("/sorry/") {
            return Some(CaptchaType::RecaptchaV2);
        }
        // Baidu/Sogou antispider
        if html.contains("wappass.baidu.com") || html.contains("/antispider") {
            return Some(CaptchaType::SliderCaptcha);
        }
        if html.contains("\u{7528}\u{6237}\u{9891}\u{7387}\u{9650}\u{5236}") {
            // 用户频率限制
            return Some(CaptchaType::SliderCaptcha);
        }
        // Ali MTop JSON / in-place 1688 punish HTML — shared with har
        // (`ali_body_looks_walled`: FAIL_SYS_*, x5secdata, TMD path,
        // punish hosts, captcha-intercept title).
        if crate::risk_markers::ali_body_looks_walled(html) {
            return Some(CaptchaType::SliderCaptcha);
        }
    }

    None
}

/// Detect a CAPTCHA in a fetched body and build a [`CaptchaEvent`].
///
/// Shared by the Tier 1 (HTTP) and Tier 2 (browser) fetch paths so both
/// surface the same `captcha_event` instead of serving a challenge as if
/// it were content.
pub fn detect_captcha_event(url: &str, body: &str) -> Option<CaptchaEvent> {
    let ct = detect_captcha_type(url, Some(body))?;
    Some(CaptchaEvent {
        engine: String::new(),
        captcha_type: ct,
        url: url.to_string(),
        detected_at: crate::now_secs(),
        hit_count: 1,
        auto_solve_attempted: false,
        auto_solve_succeeded: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wall_risk_markers_are_detected() {
        // Neutral demo table (asset separation: the shipped table is
        // empty; these assertions pin the DETECTION MECHANISM).
        crate::risk_markers::set_for_tests(crate::risk_markers::demo_table());
        // Clean API URL alone is not a captcha.
        assert!(
            detect_captcha_type("https://api.example.com/x/1.0/item.fetch/1.0/", None).is_none()
        );
        // Risk-control JSON body (HTTP 200, markers say walled).
        let blocked = r#"{"api":"item.fetch","ret":["DEMO_WALL_HIT","walledata::validate failed"],"data":{"url":"https://api.example.com/x/1.0/?punish=..."}}"#;
        assert!(matches!(
            detect_captcha_type(
                "https://api.example.com/x/1.0/item.fetch/1.0/",
                Some(blocked)
            ),
            Some(CaptchaType::SliderCaptcha)
        ));
        // Punish redirect URL.
        assert!(matches!(
            detect_captcha_type("https://wall.example.net/auth?secmark=abcd", None),
            Some(CaptchaType::SliderCaptcha)
        ));
        // Token in the body without a wall host.
        assert!(matches!(
            detect_captcha_type("https://api.example.com/x", Some(r#"{"walledata":"zzz"}"#)),
            Some(CaptchaType::SliderCaptcha)
        ));
        // Wall host inside an HTML body (script-driven redirect).
        assert!(matches!(
            detect_captcha_type(
                "https://shop.example.com/",
                Some(r#"<script>location.href="https://wall.example.net/"</script>"#)
            ),
            Some(CaptchaType::SliderCaptcha)
        ));
    }

    #[test]
    fn akamai_sec_if_cpt_interstitial_is_detected() {
        let html = r#"<html><head></head><body>
<div id="sec-if-cpt-container" role="main" style="display: none">
    <div>
        <div><p>Powered and protected by</p></div>
        <div><img src="/logo.svg" alt="Akamai"></div>
        <div><a href="/privacy">Privacy</a></div>
    </div>
</div>
</body></html>"#;
        assert!(is_akamai_sec_cpt_html(html));
        assert!(matches!(
            detect_captcha_type("https://www.businesswire.com/news/home/123", Some(html)),
            Some(CaptchaType::AkamaiChallenge)
        ));
        // Single-quoted / uppercase attribute variant.
        assert!(is_akamai_sec_cpt_html(
            "<DIV ID='sec-cpt-if' style='display:none'></DIV>"
        ));
        // Prose mentioning the token without the DOM id attribute must not trip.
        let article = "<article><p>Akamai uses sec-if-cpt-container in Bot Manager.</p></article>";
        assert!(!is_akamai_sec_cpt_html(article));
        assert!(detect_captcha_type("https://blog.example.com/post", Some(article)).is_none());
    }

    #[test]
    fn successful_mtop_payload_is_not_flagged() {
        let ok = r#"{"ret":["SUCCESS::调用成功"],"data":{"totalCnt":"397","hasNext":true,"data":[{"itemId":"1","title":"x"}]}}"#;
        assert!(
            detect_captcha_type("https://api.example.com/x/1.0/item.fetch/1.0/", Some(ok))
                .is_none()
        );
    }

    #[test]
    fn in_place_wall_pages_are_detected_on_the_clean_domain() {
        // The wall can land on the site's own domain, so host needles
        // never fire — path and body-title signals carry it.
        crate::risk_markers::set_for_tests(crate::risk_markers::demo_table());
        assert!(matches!(
            detect_captcha_type("https://shop.example.net//demo/punish?src=detail", None),
            Some(CaptchaType::SliderCaptcha)
        ));
        // The in-place variant — the product URL answers 200, only the
        // body betrays it.
        let wall = r#"<html><head><title>Demo Intercept</title></head><body><div id="nc_1_wrapper"></div></body></html>"#;
        assert!(matches!(
            detect_captcha_type("https://shop.example.net/page/list.htm", Some(wall)),
            Some(CaptchaType::SliderCaptcha)
        ));
        // A punish URL riding in a body (script-driven redirect).
        assert!(matches!(
            detect_captcha_type(
                "https://detail.example.net/offer/123.html",
                Some(r#"<script>location.href="https://detail.example.net//demo/punish"</script>"#)
            ),
            Some(CaptchaType::SliderCaptcha)
        ));
        // An ordinary page stays clean.
        assert!(
            detect_captcha_type(
                "https://shop.example.net/page/list.htm",
                Some(r#"<html><title>An Ordinary Shop</title></html>"#)
            )
            .is_none()
        );
    }
}
