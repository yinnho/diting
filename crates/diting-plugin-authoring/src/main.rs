//! `diting-plugin-authoring` — official Diting Plugin Protocol v1 server for
//! `/render`, `/render_markdown`, `/pdf`, and `/video`.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Notify;

const HDR_PLUGIN_TOKEN: &str = "x-diting-plugin-token";

#[derive(Debug)]
enum PluginError {
    BadRequest(String),
    Internal(String),
}

impl IntoResponse for PluginError {
    fn into_response(self) -> Response {
        match self {
            PluginError::BadRequest(msg) => {
                (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response()
            }
            PluginError::Internal(msg) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": msg })),
            )
                .into_response(),
        }
    }
}

async fn plugin_token_guard(
    State(expected): State<Arc<String>>,
    req: Request,
    next: Next,
) -> Response {
    if !expected.is_empty() {
        let got = req
            .headers()
            .get(HDR_PLUGIN_TOKEN)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if got != expected.as_str() {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "invalid plugin token" })),
            )
                .into_response();
        }
    }
    next.run(req).await
}

async fn health_handler() -> impl IntoResponse {
    Json(json!({
        "ok": true,
        "id": "authoring",
        "version": env!("CARGO_PKG_VERSION"),
        "protocol_version": 1
    }))
}

async fn shutdown_handler(State(notify): State<Arc<Notify>>) -> impl IntoResponse {
    notify.notify_one();
    Json(json!({ "ok": true }))
}

#[derive(Debug, Deserialize)]
struct RenderRequest {
    kind: String,
    title: String,
    #[serde(default)]
    body: Option<Vec<String>>,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default)]
    footer: Option<String>,
    #[serde(default)]
    size: Option<String>,
    #[serde(default)]
    show_crop: Option<bool>,
    #[serde(default)]
    theme: Option<String>,
    #[serde(default)]
    preset: Option<String>,
}

#[derive(Serialize)]
struct RenderResponse {
    kind: String,
    width: u32,
    height: u32,
    html: String,
}

async fn render_handler(
    Json(req): Json<RenderRequest>,
) -> Result<(StatusCode, Json<RenderResponse>), PluginError> {
    use diting_authoring::docgen::theme::Theme;

    let size_default = match req.kind.as_str() {
        "cover" | "card" => "square",
        "title" => "vertical",
        other => {
            return Err(PluginError::BadRequest(format!(
                "unknown kind {other:?} — expected one of: cover, card, title"
            )))
        }
    };
    let size = req.size.as_deref().unwrap_or(size_default);
    let theme = match (&req.preset, &req.theme) {
        (None, None) => &diting_authoring::docgen::theme::LIGHT,
        (None, Some(mode)) => {
            Theme::by_name(mode).unwrap_or(&diting_authoring::docgen::theme::LIGHT)
        }
        (Some(preset), mode) => Theme::resolve(preset, mode.as_deref().unwrap_or("light"))
            .unwrap_or(&diting_authoring::docgen::theme::LIGHT),
    };
    let (w, h) = diting_authoring::docgen::cover::dimensions(size)
        .ok_or_else(|| PluginError::BadRequest(format!("unknown size {size:?}")))?;
    let html = diting_authoring::docgen::cover::render_cover(
        &diting_authoring::docgen::cover::CoverInput {
            title: &req.title,
            subtitle: req.subtitle.as_deref(),
            footer: req.footer.as_deref(),
            body: req.body.as_deref(),
            size,
            show_crop: req.show_crop.unwrap_or(false),
            theme,
        },
    );
    Ok((
        StatusCode::OK,
        Json(RenderResponse {
            kind: req.kind,
            width: w,
            height: h,
            html,
        }),
    ))
}

#[derive(Debug, Deserialize)]
struct RenderMarkdownRequest {
    markdown: String,
    #[serde(default)]
    theme: Option<String>,
    #[serde(default)]
    preset: Option<String>,
    #[serde(default)]
    quality: Option<String>,
    #[serde(default)]
    motion: Option<bool>,
}

async fn render_markdown_handler(
    Json(req): Json<RenderMarkdownRequest>,
) -> Result<(StatusCode, Json<Value>), PluginError> {
    use diting_authoring::docgen::theme::Theme;

    let theme = match (&req.preset, &req.theme) {
        (None, None) => &diting_authoring::docgen::theme::LIGHT,
        (None, Some(mode)) => Theme::by_name(mode)
            .ok_or_else(|| PluginError::BadRequest(format!("unknown theme {mode:?}")))?,
        (Some(preset), mode) => Theme::resolve(preset, mode.as_deref().unwrap_or("light"))
            .ok_or_else(|| PluginError::BadRequest(format!("unknown preset {preset:?}")))?,
    };
    let quality = match req.quality.as_deref() {
        None => diting_authoring::docgen::checks::Quality::Standard,
        Some(name) => diting_authoring::docgen::checks::Quality::by_name(name)
            .ok_or_else(|| PluginError::BadRequest(format!("unknown quality {name:?}")))?,
    };
    let motion = req.motion.unwrap_or(false);
    let markdown = req.markdown;
    let out = tokio::task::spawn_blocking(move || {
        diting_authoring::docgen::render_with_quality(&markdown, theme, quality, motion)
    })
    .await
    .map_err(|e| PluginError::Internal(format!("render_markdown task panicked: {e}")))?;
    Ok((
        StatusCode::OK,
        Json(json!({
            "html": out.html,
            "receipt": out.receipt,
        })),
    ))
}

#[cfg(feature = "screenshot")]
#[derive(Debug, Deserialize)]
struct PdfRequest {
    #[serde(default)]
    html: Option<String>,
    #[serde(default)]
    url: String,
    #[serde(default = "default_pdf_width")]
    width: u32,
    #[serde(default = "default_pdf_height")]
    height: u32,
    #[serde(default)]
    selector: Option<String>,
    #[serde(default = "default_max_pages")]
    max_pages: usize,
    #[serde(default = "default_pdf_format")]
    format: String,
    #[serde(default = "default_pdf_quality")]
    jpeg_quality: u8,
}

#[cfg(feature = "screenshot")]
fn default_pdf_width() -> u32 {
    1280
}
#[cfg(feature = "screenshot")]
fn default_pdf_height() -> u32 {
    720
}
#[cfg(feature = "screenshot")]
fn default_max_pages() -> usize {
    64
}
#[cfg(feature = "screenshot")]
fn default_pdf_format() -> String {
    "pdf".to_string()
}
#[cfg(feature = "screenshot")]
fn default_pdf_quality() -> u8 {
    85
}

#[cfg(feature = "screenshot")]
fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[cfg(feature = "screenshot")]
fn new_local_page() -> diting::diting_browser::Page {
    let ctx = Arc::new(diting::diting_browser::BrowserContext::with_options(
        "authoring".to_string(),
        None,
        true,
    ));
    diting::diting_browser::Page::new("authoring".to_string(), ctx)
}

#[cfg(feature = "screenshot")]
async fn pdf_handler(
    Json(req): Json<PdfRequest>,
) -> Result<(StatusCode, Json<Value>), PluginError> {
    let target = if let Some(html) = req.html.as_deref() {
        format!("data:text/html;base64,{}", b64(html.as_bytes()))
    } else if !req.url.trim().is_empty() {
        req.url.clone()
    } else {
        return Err(PluginError::BadRequest("provide `html` or `url`".into()));
    };

    let res = tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(async move {
            let mut page = new_local_page();
            page.set_layout_policy(diting::diting_browser::LayoutPolicy::OnDemand);
            page.set_viewport_override(req.width as f32, req.height as f32, false, None);
            page.set_emulated_media(None, Some(Some("print".into())));
            page.navigate(&target).await.map_err(|e| e.to_string())?;

            if req.format.eq_ignore_ascii_case("pptx-native") {
                let selector = req
                    .selector
                    .clone()
                    .ok_or_else(|| "format=pptx-native requires `selector`".to_string())?;
                let (bytes, slides) = diting_authoring::pptx_native::pptx_native_deck(
                    &mut page,
                    &selector,
                    req.max_pages,
                )
                .await
                .map_err(|e| e.to_string())?;
                return Ok::<Value, String>(json!({
                    "url": page.url_string(),
                    "pages": slides,
                    "width": req.width,
                    "height": req.height,
                    "pptx_base64": b64(&bytes),
                    "format": "pptx-native",
                }));
            }

            let mode = match req.selector.as_deref() {
                Some(sel) => diting_authoring::pages::PageMode::Slides(sel.to_string()),
                None => diting_authoring::pages::PageMode::Print,
            };
            let format = if req.format.eq_ignore_ascii_case("png") {
                "png"
            } else if req.format.eq_ignore_ascii_case("pptx") {
                "pptx"
            } else if req.format.eq_ignore_ascii_case("docx") {
                "docx"
            } else {
                "pdf"
            };
            let opts = diting_authoring::pages::PagePumpOptions {
                mode,
                page_size: (req.width as f32, req.height as f32),
                max_pages: req.max_pages,
                collect_text: format == "pdf",
            };
            let set = diting_authoring::pages::render_page_set(&mut page, &opts)
                .await
                .map_err(|e| e.to_string())?;
            let count = set.pages.len();
            let mut out = json!({
                "url": page.url_string(),
                "pages": count,
                "width": req.width,
                "height": req.height,
                "format": format,
            });
            if format == "png" {
                let mut imgs = Vec::with_capacity(count);
                for p in &set.pages {
                    let png = diting_authoring::pages::png_of(p.width, p.height, &p.rgba)
                        .map_err(|e| e.to_string())?;
                    imgs.push(b64(&png));
                }
                out["pages_base64"] = json!(imgs);
            } else {
                let mut jpegs: Vec<(u32, u32, Vec<u8>)> = Vec::with_capacity(count);
                for p in &set.pages {
                    let j = diting_authoring::pages::jpeg_of(
                        p.width,
                        p.height,
                        &p.rgba,
                        req.jpeg_quality,
                    )
                    .map_err(|e| e.to_string())?;
                    jpegs.push((p.width, p.height, j));
                }
                let refs: Vec<(u32, u32, &[u8])> = jpegs
                    .iter()
                    .map(|(w, h, j)| (*w, *h, j.as_slice()))
                    .collect();
                match format {
                    "pptx" => {
                        out["pptx_base64"] =
                            json!(b64(&diting_authoring::ooxml::pptx_of_pages(&refs)));
                    }
                    "docx" => {
                        out["docx_base64"] =
                            json!(b64(&diting_authoring::ooxml::docx_of_pages(&refs)));
                    }
                    _ => {
                        let pdf_refs: Vec<(
                            u32,
                            u32,
                            &[u8],
                            &[diting::diting_layout::paint::PdfOp],
                        )> = jpegs
                            .iter()
                            .zip(set.text_ops.iter())
                            .map(|((w, h, j), ops)| (*w, *h, j.as_slice(), ops.as_slice()))
                            .collect();
                        let pdf = diting_authoring::pages::pdf_of_pages(&pdf_refs);
                        out["pdf_base64"] = json!(b64(&pdf));
                    }
                }
            }
            Ok(out)
        })
    })
    .await
    .map_err(|e| PluginError::Internal(format!("pdf task panicked: {e}")))?
    .map_err(PluginError::BadRequest)?;
    Ok((StatusCode::OK, Json(res)))
}

#[cfg(feature = "screenshot")]
#[derive(Debug, Deserialize)]
struct VideoRequest {
    #[serde(default)]
    html: Option<String>,
    #[serde(default)]
    url: String,
    #[serde(default = "default_video_width")]
    width: u32,
    #[serde(default = "default_video_height")]
    height: u32,
    #[serde(default = "default_fps")]
    fps: f64,
    #[serde(default = "default_hold_tail")]
    hold_tail_secs: f64,
    #[serde(default = "default_max_duration")]
    max_duration_secs: f64,
    #[serde(default = "default_wait_timelines")]
    wait_timelines_ms: u64,
}

#[cfg(feature = "screenshot")]
fn default_video_width() -> u32 {
    1280
}
#[cfg(feature = "screenshot")]
fn default_video_height() -> u32 {
    720
}
#[cfg(feature = "screenshot")]
fn default_fps() -> f64 {
    30.0
}
#[cfg(feature = "screenshot")]
fn default_hold_tail() -> f64 {
    0.5
}
#[cfg(feature = "screenshot")]
fn default_max_duration() -> f64 {
    30.0
}
#[cfg(feature = "screenshot")]
fn default_wait_timelines() -> u64 {
    2000
}

#[cfg(feature = "screenshot")]
async fn video_handler(
    Json(req): Json<VideoRequest>,
) -> Result<(StatusCode, Json<Value>), PluginError> {
    let target = if let Some(html) = req.html.as_deref() {
        format!("data:text/html;base64,{}", b64(html.as_bytes()))
    } else if !req.url.trim().is_empty() {
        req.url.clone()
    } else {
        return Err(PluginError::BadRequest("provide `html` or `url`".into()));
    };

    let res = tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(async move {
            let mut page = new_local_page();
            page.set_layout_policy(diting::diting_browser::LayoutPolicy::OnDemand);
            page.set_viewport_override(req.width as f32, req.height as f32, false, None);
            page.navigate(&target).await.map_err(|e| e.to_string())?;

            let opts = diting_authoring::video::TimelineVideoOptions {
                fps: req.fps,
                viewport: (req.width as f32, req.height as f32),
                hold_tail_secs: req.hold_tail_secs,
                max_duration_secs: req.max_duration_secs,
                wait_timelines: std::time::Duration::from_millis(req.wait_timelines_ms),
                audio: None,
                narration: Vec::new(),
                subtitles_srt: None,
                subtitles_language: None,
                burn_subtitles: Some(false),
            };
            let video = diting_authoring::video::render_timeline_video(&mut page, &opts)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<Value, String>(json!({
                "url": page.url_string(),
                "frames": video.frames,
                "timeline_secs": video.timeline_secs,
                "duration_secs": video.duration_secs,
                "width": video.width,
                "height": video.height,
                "video_base64": b64(&video.mp4),
                "format": "mp4",
            }))
        })
    })
    .await
    .map_err(|e| PluginError::Internal(format!("video task panicked: {e}")))?
    .map_err(PluginError::BadRequest)?;
    Ok((StatusCode::OK, Json(res)))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let bind = std::env::var("DITING_PLUGIN_BIND").unwrap_or_else(|_| "127.0.0.1:0".to_string());
    let plugin_token = Arc::new(std::env::var("DITING_PLUGIN_TOKEN").unwrap_or_default());
    let shutdown_notify = Arc::new(Notify::new());

    let protected = Router::new()
        .route("/_plugin/shutdown", post(shutdown_handler))
        .with_state(shutdown_notify.clone())
        .route("/render", post(render_handler))
        .route("/render_markdown", post(render_markdown_handler));
    #[cfg(feature = "screenshot")]
    let protected = protected
        .route("/pdf", post(pdf_handler))
        .route("/video", post(video_handler));
    let protected = protected.layer(middleware::from_fn_with_state(
        plugin_token,
        plugin_token_guard,
    ));

    let app = Router::new()
        .route("/_plugin/health", get(health_handler))
        .merge(protected);

    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!(
        "diting-plugin-authoring listening on {}",
        listener.local_addr()?
    );
    let wait_shutdown = async move {
        shutdown_notify.notified().await;
    };
    axum::serve(listener, app)
        .with_graceful_shutdown(wait_shutdown)
        .await?;
    Ok(())
}
