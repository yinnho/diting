//! Named-account, cURL-import, flow-run, and live-QR endpoints split from
//! `routers::sessions` to keep module size well under the 1,500-line cap.

use axum::extract::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::Deserialize;

use super::sessions::session_err;
use crate::session;
use crate::{AppError, account, curl_import, flow};

/// Credential transfer from a real browser: paste a DevTools "Copy as cURL"
/// command (any authenticated request from the Network panel) and get back a
/// session already carrying that login state. The human solves the CAPTCHA /
/// SMS once in Chrome; the agent picks up from there.
#[derive(Debug, Deserialize)]
pub struct ImportCurlRequest {
    /// The full copied cURL command (bash, PowerShell or cmd flavor).
    pub curl: String,
    /// Route the session's traffic through the engine proxy.
    #[serde(default)]
    pub use_proxy: bool,
    /// Attach the session to a named account: the imported login lands in
    /// the account's private jar and is written back under its name after
    /// every action — one import per identity, no clobbering.
    #[serde(default)]
    pub account: Option<String>,
}

pub(crate) async fn import_curl_handler(
    Json(req): Json<ImportCurlRequest>,
) -> Result<impl IntoResponse, AppError> {
    let account = match req.account.as_deref() {
        None => None,
        Some(name) => {
            account::validate_name(name).map_err(AppError::BadRequest)?;
            Some((crate::store::REST_OWNER.to_string(), name.to_string()))
        }
    };
    let v = curl_import::create_session_from_curl(&req.curl, req.use_proxy, account)
        .await
        .map_err(AppError::BadRequest)?;
    Ok((StatusCode::OK, Json(v)))
}

// ---------------------------------------------------------------------------
// Accounts (named login identities — the multi-account layer)
// ---------------------------------------------------------------------------

/// List the caller's accounts: metadata only (name, domains, cookie count,
/// last verify verdict) — cookie values are credentials and never leave.
pub(crate) async fn accounts_handler() -> impl IntoResponse {
    let accounts = tokio::task::spawn_blocking(|| account::list(crate::store::REST_OWNER))
        .await
        .unwrap_or_default();
    axum::Json(serde_json::json!({ "count": accounts.len(), "accounts": accounts }))
}

/// Delete an account: stored record AND live jar. Sessions currently running
/// as the account keep their in-process jar handle, but with the record gone
/// their write-backs recreate nothing.
pub(crate) async fn account_delete_handler(
    axum::extract::Path(name): axum::extract::Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let name_c = name.clone();
    let deleted =
        tokio::task::spawn_blocking(move || account::delete(crate::store::REST_OWNER, &name_c))
            .await
            .unwrap_or(false);
    if !deleted {
        return Err(AppError::NotFound(format!("no account named {name:?}")));
    }
    Ok((StatusCode::OK, Json(serde_json::json!({ "deleted": name }))))
}

#[derive(Debug, Deserialize)]
pub struct AccountVerifyRequest {
    /// The account to check.
    pub name: String,
    /// Teach-once verify spec: the page that shows login state, and a JS
    /// expression truthy when logged in (e.g.
    /// `!!document.querySelector('.user-nick')`). Remembered after the first
    /// call; later calls can pass neither and rerun the remembered spec.
    pub url: Option<String>,
    pub predicate: Option<String>,
}

/// Check whether an account is still logged in. Runs in a scratch session AS
/// the account (private jar, same egress), so the probe doubles as a cookie
/// refresh. Errors are actionable: a missing spec tells the caller to teach
/// one; a probe failure is not a logout verdict.
pub(crate) async fn account_verify_handler(
    Json(req): Json<AccountVerifyRequest>,
) -> Result<impl IntoResponse, AppError> {
    let v = account::verify(
        crate::store::REST_OWNER,
        &req.name,
        req.url.as_deref(),
        req.predicate.as_deref(),
    )
    .await
    .map_err(AppError::BadRequest)?;
    Ok((StatusCode::OK, Json(v)))
}

#[derive(Debug, Deserialize)]
pub struct AccountLoginRequest {
    /// The account to log in as (created implicitly on first use; 1-64
    /// chars of [a-zA-Z0-9_-]).
    pub name: String,
    /// The login page URL to open as this account.
    pub url: String,
    /// A JS expression truthy on the page the site lands on AFTER login.
    /// With it and no human step detected, the call waits for the automatic
    /// bounce and stamps the verify spec on success.
    pub predicate: Option<String>,
    /// Route through the engine proxy. Seeds a fresh account; an account
    /// with an existing record reuses its recorded egress.
    #[serde(default)]
    pub use_proxy: bool,
    /// Wait budget in ms for the automatic-login bounce (default 60000,
    /// clamped 1000..120000). Never spent while a human step is outstanding.
    #[serde(default = "default_login_timeout_ms")]
    pub timeout_ms: u64,
}

fn default_login_timeout_ms() -> u64 {
    60_000
}

/// Open a site's login page AS a named account: probes the generic login
/// gates the page shows (password/sms/qr/slider), and with a predicate and
/// no gates, waits once for the automatic bounce then stamps the verify
/// spec. Human steps return immediately with session_id + /live handoff;
/// cookies write back after every action, so re-calling with the same
/// arguments after the human finishes closes the loop (shared jar).
pub(crate) async fn account_login_handler(
    Json(req): Json<AccountLoginRequest>,
) -> Result<impl IntoResponse, AppError> {
    let v = account::login(
        crate::store::REST_OWNER,
        &req.name,
        &req.url,
        req.predicate.as_deref(),
        req.use_proxy,
        req.timeout_ms,
    )
    .await
    .map_err(AppError::BadRequest)?;
    Ok((StatusCode::OK, Json(v)))
}

#[derive(Debug, Deserialize)]
pub struct AccountImportBrowserRequest {
    /// The account the cookies land in (created when absent).
    pub name: String,
    /// "chrome" (macOS) | "firefox".
    pub browser: String,
    /// Profile directory name under the browser's data root ("Default",
    /// "Profile 1", "abcd.default-release"), or a path to the profile
    /// directory / cookie db. Omitted = the browser's default profile.
    pub profile: Option<String>,
    /// Keep only these sites (exact host or any subdomain). Omitted = the
    /// whole profile — an account is one browser identity.
    #[serde(default)]
    pub domains: Vec<String>,
}

/// Import a local browser profile's cookies into an account (#26): migrate an
/// existing login instead of logging in again. Chrome reads the Keychain's
/// "Chrome Safe Storage" (macOS asks once). The response is counts and hosts
/// only — imported values are credentials and never come back.
pub(crate) async fn account_import_browser_handler(
    Json(req): Json<AccountImportBrowserRequest>,
) -> Result<impl IntoResponse, AppError> {
    if !diting::diting_net::client::allow_file_access() {
        return Err(AppError::Forbidden(
            "browser profile import requires DITING_ALLOW_FILE_ACCESS=1 (or --allow-file-access)"
                .into(),
        ));
    }
    account::validate_name(&req.name).map_err(AppError::BadRequest)?;
    let browser =
        crate::browser_import::Browser::parse(&req.browser).map_err(AppError::BadRequest)?;
    let name = req.name.clone();
    let (out, total) = tokio::task::spawn_blocking(move || {
        let out = crate::browser_import::import(browser, req.profile.as_deref(), &req.domains)?;
        let total = account::import_cookies(crate::store::REST_OWNER, &req.name, &out.cookies)?;
        Ok::<_, String>((out, total))
    })
    .await
    .map_err(|e| AppError::Internal(format!("import task failed: {e}")))?
    .map_err(AppError::BadRequest)?;
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({
            "name": name,
            "imported": out.cookies.len(),
            "account_cookies": total,
            "skipped_expired": out.skipped_expired,
            "skipped_invalid": out.skipped_invalid,
            "undecryptable": out.undecryptable,
            "domains": out.domains,
        })),
    ))
}

// ---------------------------------------------------------------------------
// Flow runner
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(crate) struct FlowRunBody {
    /// Inline flow document ({create?, vars?, steps:[{op, args, expect?, save?}]}).
    #[serde(default)]
    flow: Option<serde_json::Value>,
    /// Or run a server-side workflow/<name>/flow.json asset (unknown name →
    /// error lists what's installed).
    #[serde(default)]
    name: Option<String>,
    /// Values for {{placeholders}}; wins over the flow's own vars defaults.
    #[serde(default)]
    vars: Option<serde_json::Value>,
    /// Reuse a live session (e.g. from /import/curl) instead of creating a
    /// fresh one — how login state and flows compose.
    #[serde(default)]
    session_id: Option<String>,
    /// Override the run's step-execution budget (branch loops re-run steps,
    /// so every revisit counts). Default 1000, clamped 1..=100000; wins over
    /// any max_steps the flow document declares.
    #[serde(default)]
    max_steps: Option<u64>,
}

/// Run a flow — a recorded/edited JSON session script — to completion with
/// zero model tokens. Returns the receipt: `status:ok` + `saved` outputs, or
/// `status:failed` + the failing step, reason, and a diagnostic screenshot
/// (the session stays alive for manual takeover).
pub(crate) async fn flow_run_handler(
    Json(body): Json<FlowRunBody>,
) -> Result<impl IntoResponse, AppError> {
    let mut doc =
        flow::resolve_flow_doc(body.flow, body.name.as_deref()).map_err(AppError::BadRequest)?;
    // Caller budget wins over the document's own max_steps — one read path
    // inside run_flow. Clamp at the edge so an extreme u64 cannot overflow
    // downstream counters.
    if let (Some(ms), Some(obj)) = (body.max_steps, doc.as_object_mut()) {
        obj.insert("max_steps".into(), serde_json::json!(ms.clamp(1, 100_000)));
    }
    let vars = body
        .vars
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    // #238: the run drives the GLOBAL manager one command at a time (the
    // #193 send_command shape) — a flow parked in a long wait no longer
    // holds the SESSIONS lock against every other endpoint.
    let receipt = flow::run_flow_global(&doc, &vars, body.session_id).await;
    Ok((StatusCode::OK, Json(receipt)))
}

// ---------------------------------------------------------------------------
// Live QR extraction
// ---------------------------------------------------------------------------

/// "landed": the scan took and the page moved on. A page still showing a code
/// has not landed, whatever its URL says — the WeChat store logs in on its bare
/// root (`https://store.weixin.qq.com/`), which carries no login keyword, so the
/// URL-only rule told /qr/live "logged in" and the person never saw the code
/// (2026-11-03). With no code on the page, leaving a login/passport URL is the
/// signal, as before.
fn qr_landed(url: &str, has_qr: bool) -> bool {
    if has_qr || url.is_empty() || url.starts_with("about:") {
        return false;
    }
    !login_keyword_in_url(url)
}

/// Login-page keywords, matched on word tokens (runs of ASCII
/// alphanumerics) at a token's start, end, or whole — never mid-word. A
/// bare substring test reads "sso" inside "/lesson/" and "blossom" and
/// holds "not landed" forever on a good post-scan page (2026-11-05 audit
/// finding 2); token-edge matching still catches "login.taobao.com",
/// "ssologin", "newlogin" and "loginmyseller.tmall.com".
const LOGIN_KEYWORDS: [&str; 5] = ["login", "passport", "sso", "havana", "loginmyseller"];

fn login_keyword_in_url(url: &str) -> bool {
    let mut token = String::new();
    let hit = |token: &str| {
        LOGIN_KEYWORDS
            .iter()
            .any(|k| token == *k || token.starts_with(k) || token.ends_with(k))
    };
    // The '\0' sentinel flushes the final token without a second pass.
    for c in url.chars().chain(std::iter::once('\0')) {
        if c.is_ascii_alphanumeric() {
            token.push(c.to_ascii_lowercase());
        } else if !token.is_empty() && hit(&token) {
            return true;
        } else if !token.is_empty() {
            token.clear();
        }
    }
    false
}

/// Reads the QR code the session's page is CURRENTLY showing. Login pages
/// render it three ways — a CSS background data URL (抖店), a square canvas
/// (拼多多, 淘宝/天猫) or a data-URL <img> (小红书 千帆) — and refresh it on
/// expiry; re-reading per request is what makes a "live code" possible
/// (static screenshots go stale before the person reaches the phone).
const QR_EXTRACT_JS: &str = r#"(function(){
  // Prefer agent-mounted live clones (#__xhs_live_qr / #__xhs_qr_img / #__qf_live_qr)
  // BEFORE native "二维码已过期" handling — otherwise every /qr/live poll clicks
  // refresh and returns empty while a fresh clone is already on the page.
  function fromEl(el){
    if(!el) return null;
    var s=el.src||'';
    var m=s.match(/^data:(image\/[a-z+]+);base64,(.*)/);
    if(!m) return null;
    var w=el.width||el.naturalWidth||0, h=el.height||el.naturalHeight||0;
    if(w>0&&h>0&&(w<80||Math.abs(w-h)>8)) return null;
    return [m[1],m[2]];
  }
  var live=fromEl(document.getElementById('__xhs_live_qr'))
    ||fromEl(document.getElementById('__qf_live_qr'))
    ||fromEl(document.getElementById('__xhs_qr_img'));
  if(live) return JSON.stringify({u:location.href,mime:live[0],qr:live[1]});
  // An expired code (the login SDK overlays 二维码已过期 + a refresh button
  // and does not renew it by itself): click refresh, report no code this tick.
  if(/二维码(已)?(过期|失效)|已失效/.test(document.body?document.body.innerText:'')){
    var cand=[].slice.call(document.querySelectorAll('button,a,span,div')).filter(function(x){
      var t=(x.textContent||'').trim();
      return x.children.length<=1&&(t==='刷新'||t==='点击刷新'||t==='重新获取'||t==='刷新二维码');});
    if(cand.length){cand[0].click();return JSON.stringify({u:location.href,mime:null,qr:null,refreshed:true});}
  }
  var taintedRect=null;
  function pick(){
    var e=document.querySelector('.account-center-image-content');
    if(e){var m=getComputedStyle(e).backgroundImage.match(/data:(image\/[a-z+]+);base64,([A-Za-z0-9+\/=]+)/);if(m)return [m[1],m[2]];}
    var cs=document.querySelectorAll('canvas');
    // Upper bound guards against picking up chart/game canvases on non-login
    // pages. Havana rendered its login QR at 212×212 (2026-10) then 528×528
    // (2026-11-05) — a 480 cap served a live 404 while the code was visibly
    // on the page, breaking every live_qr handoff. 1024 keeps the guard with
    // login-QR headroom.
    for(var i=0;i<cs.length;i++){var c=cs[i],w=c.width,h=c.height;
      if(w>=80&&w<=1024&&Math.abs(w-h)<=4){try{var d=c.toDataURL('image/png').match(/data:(image\/png);base64,(.*)/);if(d)return [d[1],d[2]];}catch(x){
        if(!taintedRect){var st=getComputedStyle(c),rc=c.getBoundingClientRect();
          if(st.display!=='none'&&st.visibility!=='hidden'&&parseFloat(st.opacity)>0.05&&rc.width>=60&&rc.width<=1024&&Math.abs(rc.width-rc.height)<=8&&rc.right>0&&rc.bottom>0){
            taintedRect=[rc.left,rc.top,rc.width,rc.height];}}}}}
    var im=document.querySelectorAll('img');
    for(var j=0;j<im.length;j++){
      if(im[j].id==='__xhs_live_qr'||im[j].id==='__qf_live_qr'||im[j].id==='__xhs_qr_img') continue;
      var s=im[j].src||'';var m3=s.match(/^data:(image\/[a-z+]+);base64,(.*)/);
      if(m3){var ir=im[j].getBoundingClientRect();
        var iw=im[j].width||im[j].naturalWidth||Math.round(ir.width);
        var ih=im[j].height||im[j].naturalHeight||Math.round(ir.height);
        if(iw>=80&&Math.abs(iw-ih)<=6)return [m3[1],m3[2]];}}
    return null;
  }
  var r=pick();
  return JSON.stringify({u:location.href,mime:r?r[0]:null,qr:r?r[1]:null,tainted_rect:r?null:taintedRect});
})()"#;

#[derive(Debug, Deserialize)]
pub struct QrQuery {
    #[serde(default)]
    pub json: Option<String>,
}

/// Allowlisted raster image MIME types for `GET /session/:id/qr`.
/// Deliberately excludes `image/svg+xml` so a malicious page cannot inject an
/// active SVG `<script>` payload served same-origin on the Diting API host.
fn allowed_qr_mime(mime: &str) -> Option<&'static str> {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/webp" => Some("image/webp"),
        "image/gif" => Some("image/gif"),
        _ => None,
    }
}

/// Sniff the true raster image MIME type from decoded magic bytes.
/// Sites like WeChat Shop (`store.weixin.qq.com`) serve JPEG bytes (`/9j/...`)
/// inside a `data:image/png;base64,...` URI; emitting the real MIME type keeps
/// responses valid under `X-Content-Type-Options: nosniff`.
fn sniff_qr_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Cap encoded QR data-URI payload before base64 decoding (8 MiB b64 ≈ 6 MiB raw).
const MAX_QR_BASE64_BYTES: usize = 8 * 1024 * 1024;

/// Validate and clamp a `[x, y, w, h]` viewport bounding rect reported for a
/// cross-origin tainted square QR `<canvas>` (e.g., PDD drawing a CDN logo onto
/// its QR canvas). Trusted host-side `CaptureRgba` crops this rect directly so
/// page JS keeps strict WHATWG origin-clean `SecurityError` semantics while
/// `/session/:id/qr` and `/qr/live` still serve the visible QR code.
fn parse_tainted_qr_rect(v: &serde_json::Value) -> Option<(f32, f32, f32, f32)> {
    let arr = v.get("tainted_rect")?.as_array()?;
    if arr.len() != 4 {
        return None;
    }
    let x = arr[0].as_f64()?;
    let y = arr[1].as_f64()?;
    let w = arr[2].as_f64()?;
    let h = arr[3].as_f64()?;
    if ![x, y, w, h].iter().all(|n| n.is_finite()) {
        return None;
    }
    if !(60.0..=1024.0).contains(&w) || !(60.0..=1024.0).contains(&h) || (w - h).abs() > 8.0 {
        return None;
    }
    let rx = x.max(0.0);
    let ry = y.max(0.0);
    let rw = (x + w) - rx;
    let rh = (y + h) - ry;
    if rw < 60.0 || rh < 60.0 {
        return None;
    }
    Some((rx as f32, ry as f32, rw as f32, rh as f32))
}

/// Confirm a cropped RGBA canvas capture actually holds dark-and-light QR
/// modules rather than an uninitialized blank/white/transparent box.
#[cfg(any(feature = "screenshot", test))]
fn has_qr_visual_contrast(rgba: &[u8]) -> bool {
    let total = rgba.len() / 4;
    if total < 64 {
        return false;
    }
    let mut dark = 0usize;
    let mut light = 0usize;
    for px in rgba.as_chunks::<4>().0 {
        if px[3] < 128 {
            continue;
        }
        // Rec.601 integer luma approximation in 0..=255.
        let luma = (u32::from(px[0]) * 77 + u32::from(px[1]) * 150 + u32::from(px[2]) * 29) >> 8;
        if luma < 110 {
            dark += 1;
        } else if luma > 165 {
            light += 1;
        }
    }
    dark.saturating_mul(50) >= total && light.saturating_mul(50) >= total
}

#[cfg(feature = "screenshot")]
async fn capture_tainted_qr_png(
    session_id: &str,
    clip: (f32, f32, f32, f32),
) -> Result<Option<Vec<u8>>, AppError> {
    let (w, h, rgba) =
        session::send_command(session_id, |reply| session::SessionCommand::CaptureRgba {
            full_page: false,
            scale: 2.0,
            clip: Some(clip),
            reply,
        })
        .await
        .map_err(session_err)?;
    if w == 0 || h == 0 || !has_qr_visual_contrast(&rgba) {
        return Ok(None);
    }
    let png = diting::diting_layout::image::encode_png_rgba(w, h, &rgba)
        .map_err(|e| AppError::Internal(format!("QR capture encode: {e}")))?;
    Ok(Some(png))
}

fn qr_image_response(content_type: &'static str, bytes: Vec<u8>) -> axum::response::Response {
    (
        StatusCode::OK,
        [
            (axum::http::header::CONTENT_TYPE, content_type),
            (axum::http::header::CACHE_CONTROL, "no-store"),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                axum::http::header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox",
            ),
        ],
        bytes,
    )
        .into_response()
}

/// `GET /session/:id/qr` → the current QR image (404 when the page shows none);
/// `?json=1` → `{url, qr, landed}` without the bytes.
pub(crate) async fn session_qr_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::extract::Query(q): axum::extract::Query<QrQuery>,
) -> Result<axum::response::Response, AppError> {
    let raw = session::send_command(&id, |reply| session::SessionCommand::Eval {
        script: QR_EXTRACT_JS.to_string(),
        timeout_ms: Some(8000),
        reply,
    })
    .await
    .map_err(session_err)?;
    let raw_s = match &raw {
        serde_json::Value::String(t) => t.clone(),
        other => other.to_string(),
    };
    let v: serde_json::Value = serde_json::from_str(&raw_s).unwrap_or(serde_json::Value::Null);
    let url = v["u"].as_str().unwrap_or("").to_string();
    let b64 = v["qr"].as_str();
    let safe_mime = v["mime"].as_str().and_then(allowed_qr_mime);
    let has_safe_qr = b64.is_some() && safe_mime.is_some();

    #[cfg(feature = "screenshot")]
    let tainted_png: Option<Vec<u8>> = if !has_safe_qr {
        if let Some(clip) = parse_tainted_qr_rect(&v) {
            capture_tainted_qr_png(&id, clip).await?
        } else {
            None
        }
    } else {
        None
    };
    #[cfg(not(feature = "screenshot"))]
    let tainted_png: Option<Vec<u8>> = {
        let _ = parse_tainted_qr_rect(&v);
        None
    };

    let has_qr = has_safe_qr || tainted_png.is_some();
    if q.json.is_some() {
        let landed = qr_landed(&url, has_qr);
        return Ok(
            Json(serde_json::json!({ "url": url, "qr": has_qr, "landed": landed })).into_response(),
        );
    }
    if let Some(png) = tainted_png {
        return Ok(qr_image_response("image/png", png));
    }
    let (Some(b64), Some(mime)) = (b64, safe_mime) else {
        return Err(AppError::NotFound(
            "no QR code on the page right now".into(),
        ));
    };
    if b64.len() > MAX_QR_BASE64_BYTES {
        return Err(AppError::PayloadTooLarge(format!(
            "QR image payload exceeds {} bytes",
            MAX_QR_BASE64_BYTES
        )));
    }
    let bytes = {
        {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.decode(b64)
        }
        .map_err(|e| AppError::Internal(format!("QR decode: {e}")))?
    };
    let content_type = sniff_qr_mime(&bytes).unwrap_or(mime);
    Ok(qr_image_response(content_type, bytes))
}

/// `GET /session/:id/qr/live` — the self-refreshing scan page (`web/qr-live.html`).
pub(crate) async fn session_qr_live_handler() -> axum::response::Html<&'static str> {
    axum::response::Html(include_str!("../../../../web/qr-live.html"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_landed_needs_the_code_gone() {
        // WeChat store: login page on the bare root, code showing → not landed.
        assert!(!qr_landed("https://store.weixin.qq.com/", true));
        // Same page after the scan: code gone, store home → landed.
        assert!(qr_landed("https://store.weixin.qq.com/shop/home", false));
        // Classic login URLs stay not-landed even while the code renews.
        assert!(!qr_landed(
            "https://login.taobao.com/member/login.jhtml",
            false
        ));
        assert!(!qr_landed("about:blank", false));
        assert!(!qr_landed("", false));
    }

    #[test]
    fn qr_canvas_gate_admits_havana_528() {
        // 2026-11-05 live case: havana renders its login QR at 528×528 (was
        // 212×212 in October). The 480 cap made /session/:id/qr 404 while the
        // code was visibly on the page — every live_qr handoff broke. The
        // extractor is page JS (no DOM to run it on here), so pin the bound
        // itself: change the gate, change this test.
        assert!(
            QR_EXTRACT_JS.contains("w>=80&&w<=1024"),
            "canvas gate must admit 528×528 login QRs"
        );
        assert!(
            !QR_EXTRACT_JS.contains("w<=480"),
            "stale 480 cap re-introduced"
        );
    }

    #[test]
    fn qr_landed_login_keywords_need_a_word_edge() {
        // Mid-word hits are not login pages: "/lesson/" carries "sso"
        // inside "lesson", "blossom" carries it inside "blossom" — the
        // substring rule held "not landed" forever on these.
        assert!(qr_landed(
            "https://edu.example.com/lesson/123?from=home",
            false
        ));
        assert!(qr_landed("https://example.com/flowers/blossom", false));
        // Token-edge hits still count: exact, prefix ("ssologin"), suffix
        // ("newlogin"), host label ("loginmyseller.tmall.com").
        assert!(!qr_landed("https://member.example.com/ssologin", false));
        assert!(!qr_landed("https://passport.taobao.com/newlogin", false));
        assert!(!qr_landed("https://loginmyseller.tmall.com/", false));
        assert!(!qr_landed("https://example.com/sso/login_panel", false));
        assert!(!qr_landed(
            "https://login.taobao.com/member/login.jhtml",
            false
        ));
    }

    #[test]
    fn round57_qr_mime_allowlist_blocks_svg_xss_and_accepts_raster() {
        assert_eq!(allowed_qr_mime("image/png"), Some("image/png"));
        assert_eq!(allowed_qr_mime("IMAGE/JPEG"), Some("image/jpeg"));
        assert_eq!(allowed_qr_mime("image/webp"), Some("image/webp"));
        assert_eq!(allowed_qr_mime("image/gif"), Some("image/gif"));
        // Active HTML/SVG MIME types must be rejected so untrusted pages cannot
        // serve same-origin script payloads through /session/:id/qr.
        assert_eq!(allowed_qr_mime("image/svg+xml"), None);
        assert_eq!(allowed_qr_mime("image/svg+xml; charset=utf-8"), None);
        assert_eq!(allowed_qr_mime("text/html"), None);
        assert_eq!(allowed_qr_mime("application/javascript"), None);
    }

    #[test]
    fn qr_mime_sniffs_jpeg_bytes_inside_mislabeled_png_data_uri() {
        // WeChat Shop serves JPEG bytes (`/9j/...`) under `data:image/png;base64,`.
        // Sniffing magic bytes ensures `Content-Type` matches `nosniff`.
        assert_eq!(
            sniff_qr_mime(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]),
            Some("image/jpeg")
        );
        assert_eq!(
            sniff_qr_mime(b"\x89PNG\r\n\x1a\n\x00\x00"),
            Some("image/png")
        );
        assert_eq!(sniff_qr_mime(b"GIF89a\x01\x00"), Some("image/gif"));
        assert_eq!(
            sniff_qr_mime(b"RIFF\x24\x00\x00\x00WEBP"),
            Some("image/webp")
        );
        assert_eq!(sniff_qr_mime(b"<svg></svg>"), None);
    }

    #[test]
    fn tainted_qr_rect_and_contrast_guards() {
        assert_eq!(
            parse_tainted_qr_rect(&serde_json::json!({ "tainted_rect": [1079, 340, 120, 120] })),
            Some((1079.0, 340.0, 120.0, 120.0))
        );
        // Non-square, tiny, or huge canvases are rejected.
        assert_eq!(
            parse_tainted_qr_rect(&serde_json::json!({ "tainted_rect": [0, 0, 200, 100] })),
            None
        );
        assert_eq!(
            parse_tainted_qr_rect(&serde_json::json!({ "tainted_rect": [0, 0, 40, 40] })),
            None
        );
        assert_eq!(
            parse_tainted_qr_rect(&serde_json::json!({ "tainted_rect": [0, 0, 1200, 1200] })),
            None
        );

        // Blank white, blank transparent, and solid black all fail contrast check.
        let white = vec![255u8; 16 * 16 * 4];
        assert!(!has_qr_visual_contrast(&white));
        let empty = vec![0u8; 16 * 16 * 4];
        assert!(!has_qr_visual_contrast(&empty));
        let mut black = vec![0u8; 16 * 16 * 4];
        for px in black.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        assert!(!has_qr_visual_contrast(&black));

        // Checkerboard black/white passes.
        let mut qr = vec![255u8; 16 * 16 * 4];
        for (i, px) in qr.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if i % 2 == 0 {
                px[0] = 0;
                px[1] = 0;
                px[2] = 0;
                px[3] = 255;
            }
        }
        assert!(has_qr_visual_contrast(&qr));
    }
}
