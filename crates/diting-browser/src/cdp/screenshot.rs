//! `Page.captureScreenshot`: the session's own capture — the live viewport
//! band, or the whole document when the client asked past the viewport — cut
//! down to the `clip` the client asked for. Playwright sends a clip on every
//! screenshot, and an element screenshot answered with the whole viewport is
//! a wrong picture the client cannot tell from a right one.
//!
//! A clip is taken as Chrome takes one (`PageHandler::CaptureScreenshot`
//! and Blink's `DevToolsEmulator`, Chrome 158 measured): the image is
//! `round(edge × dpr × scale)` device pixels on each edge, one at least; its
//! corner is the clip's own, to the nearest device pixel; the page is
//! rasterized at `dpr × scale` over the layout viewport it already has — a
//! bar half the viewport wide stays that, it is not laid out to the clip. A
//! rect that starts left of the document is special in Blink: it gets
//! neither the offset nor the scale, and is answered with the viewport's
//! top-left corner at the page's own `dpr`.
//!
//! Both viewport and full-document captures render directly from the live DOM
//! and layout cache (`Page::capture_rgba`, zero `outerHTML` re-parse). Below 1x
//! there is no raster and above 3x none is allocated; both are refused.
//!
//! What lies under no capture is white. The band covers the viewport and the
//! document capture the document; a rect past the edge of either is filled
//! out to its own size, and one off the viewport is asked of the document
//! only when `captureBeyondViewport` says so. A rect on the viewport is
//! always cut from the viewport band — whatever the flag says.
//!
//! The parameters are read as Chrome reads them ([`params`]): five numbers
//! in a `clip`, none left out, and a clip of no width or of no height is
//! refused in Chrome's words.
//!
//! Where Chrome's answers differ, in words:
//! - It answers a clip with a negative size or a scale of 0 with the whole
//!   view; here each is refused — an image of something else is not what
//!   was asked for.
//! - `fromSurface: false` is a snapshot of the browser window, and there is
//!   no window.
//! - png and jpeg are encoded; webp is not encoded.
//! - Under no page content it paints the page's canvas colour — the root's
//!   background, else the body's — where the engine paints an element's
//!   background over that element's box only; white is what it paints below
//!   a page shorter than the viewport, so white is what fills here.
//! - At a scale that is not a whole number each engine rounds the clip's
//!   corner its own way, and a pixel here is not a pixel there.
//!
//! A clip past [`MAX_PIXELS`] is refused in Chrome's words for a capture it
//! cannot make.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use diting::diting_layout::image::{encode_png_rgba, encode_png_rgba_fastest, DecodedImage};
use serde_json::{json, Value};

use super::params::{invalid, kinds, number, object, optional_boolean, optional_string, Kind};
use super::{forward, ok, page_of, session_msg, Failure, Out, SharedHub};
use crate::session::{send_command, SessionCommand};

const METHOD: &str = "Page.captureScreenshot";
/// The largest raster the session allocates for (`resolve_dpr` clamps at it).
const MAX_SCALE: f64 = 3.0;
/// Rects this close to an edge are taken as on it: scroll offsets and
/// Playwright's integer-enclosing rects are not always exact.
const EDGE: f64 = 1.0;
/// The most device pixels one image is allocated for (64M px = 256 MiB RGBA8).
/// Prevents single-call 1+ GiB OOM allocations via giant clips or viewports.
pub(super) const MAX_PIXELS: u64 = 64 * 1024 * 1024;

/// A `clip`: CSS pixels inside the document, rasterized at `scale`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Clip {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    scale: f64,
}

/// The page as the capture meets it, CSS pixels.
#[derive(Debug, PartialEq)]
struct Geometry {
    scroll_x: f64,
    scroll_y: f64,
    view_width: f64,
    view_height: f64,
    content_width: f64,
    content_height: f64,
    /// What the page reports as `devicePixelRatio`.
    dpr: f64,
}

/// A rect in device pixels, to cut out of a capture: its top-left corner
/// from the capture's — negative when it starts above or left of it — and
/// its size.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Cut {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[derive(Debug, PartialEq)]
enum Take {
    /// The visible viewport, whole.
    Viewport,
    /// The document, whole.
    Document,
    /// The rect, cut out of the viewport band or — when `true` — of the
    /// whole document.
    Cut(Cut, bool),
    /// The rect, white: under no capture the client asked for.
    Plain(Cut),
}

pub(super) async fn capture(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    // Every field is read before any value is looked at, as Chrome reads them.
    let format = optional_string(params, "format")?;
    kinds(
        params,
        &[
            ("quality", Kind::Integer),
            ("fromSurface", Kind::Bool),
            ("captureBeyondViewport", Kind::Bool),
            ("optimizeForSpeed", Kind::Bool),
        ],
    )?;
    let clip = match object(params, "clip")? {
        None => None,
        Some(clip) => Some(clip_of(clip)?),
    };
    let beyond = optional_boolean(params, "captureBeyondViewport")? == Some(true);
    let optimize_for_speed = optional_boolean(params, "optimizeForSpeed")? == Some(true);
    // Chrome's words, in Chrome's order — before it looks at the format.
    if clip.is_some_and(|clip| clip.width == 0.0) {
        return Err("Cannot take screenshot with 0 width.".into());
    }
    if clip.is_some_and(|clip| clip.height == 0.0) {
        return Err("Cannot take screenshot with 0 height.".into());
    }
    let format = format.unwrap_or("png");
    match format {
        "png" => {}
        "jpeg" | "webp" => {
            return Err(Failure::from(format!(
                "{METHOD}: only png is supported, not '{format}'"
            )));
        }
        _ => return Err(invalid("Invalid image format")),
    }
    if optional_boolean(params, "fromSurface")? == Some(false) {
        return Err(Failure::from(format!(
            "{METHOD}: fromSurface false is not supported; diting captures the page and has no window"
        )));
    }
    let mut out = Out::default();
    let metrics = forward(
        hub.clone(),
        session,
        "Page.getLayoutMetrics",
        &json!({}),
        &mut out,
    )
    .await?;
    let ratio = forward(
        hub.clone(),
        session,
        "Runtime.evaluate",
        &json!({ "expression": "devicePixelRatio", "returnByValue": true }),
        &mut out,
    )
    .await?;
    let dpr = ratio["result"]["value"]
        .as_f64()
        .filter(|dpr| dpr.is_finite() && *dpr > 0.0)
        .map(|dpr| dpr.clamp(1.0, MAX_SCALE))
        .unwrap_or(1.0);
    let geom = geometry_of(&metrics, dpr);
    let (take, scale) = plan(&geom, clip, beyond)?;
    let engine_session = {
        let guard = hub.lock().await;
        page_of(&guard, session)?.engine_session.clone()
    };
    let data = match &take {
        Take::Plain(size) => {
            let size = *size;
            tokio::task::spawn_blocking(move || white_base64(&size, optimize_for_speed))
                .await
                .map_err(|err| {
                    Failure::from(format!("{METHOD}: screenshot task failed: {err}"))
                })??
        }
        Take::Viewport => {
            let mut image = raster_rgba(&engine_session, false, scale, None).await?;
            composite_iframes_rgba(&engine_session, &mut image, false, scale, (0.0, 0.0)).await?;
            tokio::task::spawn_blocking(move || encoded(image, optimize_for_speed))
                .await
                .map_err(|err| {
                    Failure::from(format!("{METHOD}: screenshot task failed: {err}"))
                })??
        }
        Take::Document => {
            let mut image = raster_rgba(&engine_session, true, scale, None).await?;
            composite_iframes_rgba(&engine_session, &mut image, true, scale, (0.0, 0.0)).await?;
            tokio::task::spawn_blocking(move || encoded(image, optimize_for_speed))
                .await
                .map_err(|err| {
                    Failure::from(format!("{METHOD}: screenshot task failed: {err}"))
                })??
        }
        Take::Cut(cut, whole_doc) => {
            if *whole_doc {
                // Direct clip-band rasterization: paint ONLY the intersection
                // of `cut` with the document instead of allocating a full-page
                // multi-thousand-pixel RGBA canvas just to crop a small rect.
                let doc_w_px = (geom.view_width.clamp(1.0, 16_000.0) * scale).round() as i32;
                let doc_h_px = (geom
                    .content_height
                    .max(geom.view_height)
                    .clamp(1.0, 16_000.0)
                    * scale)
                    .round() as i32;
                let ix0 = cut.x.max(0);
                let iy0 = cut.y.max(0);
                let ix1 = cut.x.saturating_add(cut.width as i32).min(doc_w_px);
                let iy1 = cut.y.saturating_add(cut.height as i32).min(doc_h_px);
                if ix1 <= ix0 || iy1 <= iy0 {
                    let size = *cut;
                    tokio::task::spawn_blocking(move || white_base64(&size, optimize_for_speed))
                        .await
                        .map_err(|err| {
                            Failure::from(format!("{METHOD}: screenshot task failed: {err}"))
                        })??
                } else {
                    let clip_css = (
                        ix0 as f32 / scale as f32,
                        iy0 as f32 / scale as f32,
                        (ix1 - ix0) as f32 / scale as f32,
                        (iy1 - iy0) as f32 / scale as f32,
                    );
                    let mut image =
                        raster_rgba(&engine_session, true, scale, Some(clip_css)).await?;
                    composite_iframes_rgba(
                        &engine_session,
                        &mut image,
                        true,
                        scale,
                        (clip_css.0 as f64, clip_css.1 as f64),
                    )
                    .await?;
                    let exact = cut.x == ix0
                        && cut.y == iy0
                        && image.width == cut.width
                        && image.height == cut.height;
                    let rel_cut = Cut {
                        x: cut.x - ix0,
                        y: cut.y - iy0,
                        width: cut.width,
                        height: cut.height,
                    };
                    tokio::task::spawn_blocking(move || {
                        let out_img = if exact {
                            image
                        } else {
                            cut_out(&image, &rel_cut)
                        };
                        encoded(out_img, optimize_for_speed)
                    })
                    .await
                    .map_err(|err| {
                        Failure::from(format!("{METHOD}: screenshot task failed: {err}"))
                    })??
                }
            } else {
                let mut image = raster_rgba(&engine_session, false, scale, None).await?;
                composite_iframes_rgba(&engine_session, &mut image, false, scale, (0.0, 0.0))
                    .await?;
                let cut = *cut;
                tokio::task::spawn_blocking(move || {
                    encoded(cut_out(&image, &cut), optimize_for_speed)
                })
                .await
                .map_err(|err| {
                    Failure::from(format!("{METHOD}: screenshot task failed: {err}"))
                })??
            }
        }
    };
    out.frames
        .push(ok(id, Some(session), json!({ "data": data })));
    Ok(out)
}

/// A `clip` as Chrome reads one: five numbers, none left out.
fn clip_of(value: &Value) -> Result<Clip, Failure> {
    let clip = Clip {
        x: number(value, "x")?,
        y: number(value, "y")?,
        width: number(value, "width")?,
        height: number(value, "height")?,
        scale: number(value, "scale")?,
    };
    if clip.width < 0.0 || clip.height < 0.0 || clip.scale <= 0.0 {
        return Err(format!("{METHOD}: clip needs a positive scale and sizes from 0 up").into());
    }
    Ok(clip)
}

fn geometry_of(metrics: &Value, dpr: f64) -> Geometry {
    let f = |a: &str, b: &str| metrics[a][b].as_f64().unwrap_or(0.0);
    Geometry {
        scroll_x: f("layoutViewport", "pageX"),
        scroll_y: f("layoutViewport", "pageY"),
        view_width: f("visualViewport", "clientWidth"),
        view_height: f("visualViewport", "clientHeight"),
        content_width: f("contentSize", "width"),
        content_height: f("contentSize", "height"),
        dpr,
    }
}

/// What to capture for a `clip` (`None` is the visible viewport) and the
/// device pixels per CSS pixel to rasterize at. A rect is in document
/// pixels; from the document when it runs past the viewport and `beyond`
/// says so, otherwise from the viewport band wherever it reaches.
fn plan(geometry: &Geometry, clip: Option<Clip>, beyond: bool) -> Result<(Take, f64), String> {
    let Some(clip) = clip else {
        let (w, h) = if beyond {
            (geometry.content_width, geometry.content_height)
        } else {
            (geometry.view_width, geometry.view_height)
        };
        let eff_dpr = geometry.dpr.clamp(1.0, MAX_SCALE);
        let px_w = (w.max(0.0) * eff_dpr).ceil();
        let px_h = (h.max(0.0) * eff_dpr).ceil();
        if !px_w.is_finite() || !px_h.is_finite() || px_w * px_h > MAX_PIXELS as f64 {
            return Err("Unable to capture screenshot".to_string());
        }
        return Ok((
            if beyond {
                Take::Document
            } else {
                Take::Viewport
            },
            eff_dpr,
        ));
    };
    let scale = clip.scale * geometry.dpr;
    if scale < 1.0 - f64::EPSILON || scale > MAX_SCALE + f64::EPSILON {
        return Err(format!(
            "{METHOD}: {scale} pixels per CSS pixel is not supported; diting captures between 1 and 3"
        ));
    }
    let size = cut(0.0, 0.0, clip.width, clip.height, scale);
    // Chrome's words for its own bound (a 100000×100000 clip, measured):
    // the padding would be an image no raster here is allocated for.
    if u64::from(size.width) * u64::from(size.height) > MAX_PIXELS {
        return Err("Unable to capture screenshot".to_string());
    }
    // Blink drops the whole override for a rect that starts left of the
    // document: no offset and no scale, so the page's own dpr and the
    // viewport's corner, cut to the size the clip asked for.
    if clip.x < 0.0 {
        return Ok((Take::Cut(Cut { x: 0, y: 0, ..size }, false), geometry.dpr));
    }
    let g = geometry;
    let Clip {
        x,
        y,
        width,
        height,
        scale: _,
    } = clip;
    if near(x, g.scroll_x)
        && near(y, g.scroll_y)
        && near(width, g.view_width)
        && near(height, g.view_height)
    {
        return Ok((Take::Viewport, scale));
    }
    let (right, bottom) = (x + width, y + height);
    let on_band = x < g.scroll_x + g.view_width
        && right > g.scroll_x
        && y < g.scroll_y + g.view_height
        && bottom > g.scroll_y;
    let inside = x >= g.scroll_x
        && y >= g.scroll_y
        && right <= g.scroll_x + g.view_width + EDGE
        && bottom <= g.scroll_y + g.view_height + EDGE;
    if !beyond || inside {
        // The band is the live page, and covers no more than the viewport.
        return Ok(if on_band {
            (
                Take::Cut(
                    cut(x - g.scroll_x, y - g.scroll_y, width, height, scale),
                    false,
                ),
                scale,
            )
        } else {
            (Take::Plain(size), scale)
        });
    }
    // A rect that is the document needs no cutting — and no second
    // encode of a tall image.
    if x <= EDGE
        && y <= EDGE
        && (right - g.content_width).abs() <= EDGE
        && (bottom - g.content_height).abs() <= EDGE
    {
        return Ok((Take::Document, scale));
    }
    Ok((Take::Cut(cut(x, y, width, height, scale), true), scale))
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() <= EDGE
}

/// A rect `width` × `height` CSS pixels whose corner is `x`, `y` CSS pixels
/// from the capture's, rasterized at `scale`: the corner and each edge land
/// on the nearest device pixel — half a pixel away from zero, as Chrome
/// rounds — and an edge is one device pixel at least.
fn cut(x: f64, y: f64, width: f64, height: f64, scale: f64) -> Cut {
    let px = |css: f64| (css * scale).round() as i32;
    Cut {
        x: px(x),
        y: px(y),
        width: (px(width) as u32).max(1),
        height: (px(height) as u32).max(1),
    }
}

/// The session's own live RGBA capture: viewport band or whole document at
/// `scale`, without intermediate PNG or base64 encoding.
async fn raster_rgba(
    engine_session: &str,
    whole_document: bool,
    scale: f64,
    clip: Option<(f32, f32, f32, f32)>,
) -> Result<DecodedImage, String> {
    let (w, h, rgba) = send_command(engine_session, |reply| SessionCommand::CaptureRgba {
        full_page: whole_document,
        scale: scale as f32,
        clip,
        reply,
    })
    .await
    .map_err(session_msg)?;
    Ok(DecodedImage::new(w, h, rgba))
}

struct IframeComposite {
    x: f64,
    y: f64,
    cw: f64,
    ch: f64,
    scale_x: f64,
    root_nid: u32,
}

async fn collect_visible_iframes(
    engine_session: &str,
    whole_document: bool,
) -> Vec<IframeComposite> {
    let whole = if whole_document { "true" } else { "false" };
    let script = format!(
        r#"(function(){{
  var __c = globalThis.__diting_cdp;
  var __cw = __c && __c.isoCleanWin;
  var __cpGet = __c && __c.isoCleanProtoGet;
  var __call = (__c && __c.fnCall) || Function.prototype.call.bind(Function.prototype.call);
  var __docCtor = (__cw && __cw.Document && __cw.Document.value) || globalThis.Document;
  var __elCtor = (__cw && __cw.Element && __cw.Element.value) || globalThis.Element;
  var __ifrCtor = (__cw && __cw.HTMLIFrameElement && __cw.HTMLIFrameElement.value) || globalThis.HTMLIFrameElement;
  var __docP = __cpGet && __docCtor && __docCtor.prototype ? __cpGet(__docCtor.prototype) : null;
  var __elP = __cpGet && __elCtor && __elCtor.prototype ? __cpGet(__elCtor.prototype) : null;
  var __ifrP = __cpGet && __ifrCtor && __ifrCtor.prototype ? __cpGet(__ifrCtor.prototype) : null;
  var __doc = (__cw && __cw.document && __cw.document.get) ? __call(__cw.document.get, globalThis) : document;
  var __qsa = (__docP && __docP.querySelectorAll && __docP.querySelectorAll.value) || (__doc && __doc.querySelectorAll);
  var list = typeof __qsa === 'function' ? __call(__qsa, __doc, 'iframe') : [];
  if (!list || !list.length) return [];
  var out = [];
  var sx = (__cw && __cw.scrollX && __cw.scrollX.get ? __call(__cw.scrollX.get, globalThis) : window.scrollX) || 0;
  var sy = (__cw && __cw.scrollY && __cw.scrollY.get ? __call(__cw.scrollY.get, globalThis) : window.scrollY) || 0;
  var geomFn = (__c && __c.iframeHostGeom) || null;
  var __cdGet = __ifrP && __ifrP.contentDocument && __ifrP.contentDocument.get;
  var __deGet = __docP && __docP.documentElement && __docP.documentElement.get;
  var __gbcr = __elP && __elP.getBoundingClientRect && __elP.getBoundingClientRect.value;
  for (var i = 0; i < list.length; i++) {{
    var f = list[i];
    var doc = null;
    try {{ doc = __cdGet ? __call(__cdGet, f) : f.contentDocument; }} catch (_) {{}}
    var docEl = null;
    try {{ docEl = doc ? (__deGet ? __call(__deGet, doc) : doc.documentElement) : null; }} catch (_) {{}}
    if (!doc || !docEl) continue;
    var g = null;
    if (typeof geomFn === 'function') {{
      try {{
        g = geomFn(f, '');
      }} catch (_) {{}}
    }}
    var x, y, cw, ch, scx;
    if (g && g.length >= 15 && g[2] > 0 && g[3] > 0) {{
      var bx = g[0], by = g[1];
      cw = Math.round(g[2]); ch = Math.round(g[3]);
      var a = g[4], b = g[5], c = g[6], d = g[7], ex = g[8], ey = g[9];
      var shx = g[10], shy = g[11], blpl = g[12], btpt = g[13], fixed = g[14];
      var lx = bx + blpl, ly = by + btpt;
      x = a * lx + c * ly + ex + shx - (({whole} || fixed) ? 0 : sx);
      y = b * lx + d * ly + ey + shy - (({whole} || fixed) ? 0 : sy);
      scx = Math.hypot(a, b) || 1;
    }} else {{
      var r = typeof __gbcr === 'function' ? __call(__gbcr, f) : (f.getBoundingClientRect ? f.getBoundingClientRect() : null);
      if (!r || r.width <= 0 || r.height <= 0) continue;
      x = r.left + ({whole} ? sx : 0);
      y = r.top + ({whole} ? sy : 0);
      cw = Math.round(r.width);
      ch = Math.round(r.height);
      scx = 1;
    }}
    if (cw <= 0 || ch <= 0) continue;
    var __fh = (__c && __c.iframeHandles) ? __c.iframeHandles(f) : null;
    var idoc = (__fh && __fh.doc) || doc;
    var rEl = (idoc && idoc._root) || docEl;
    var rNidRaw = (rEl && globalThis._nodeId) ? globalThis._nodeId(rEl) : undefined;
    if (rNidRaw === undefined || rNidRaw === null) continue;
    out.push({{ x: x, y: y, cw: cw, ch: ch, scx: scx, rootNid: rNidRaw }});
  }}
  return out;
}})()"#
    );
    let val = send_command(engine_session, |reply| SessionCommand::EvalPrivileged {
        script,
        timeout_ms: Some(2000),
        reply,
    })
    .await
    .ok();
    let Some(arr) = val.as_ref().and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            Some(IframeComposite {
                x: item.get("x")?.as_f64()?,
                y: item.get("y")?.as_f64()?,
                cw: item.get("cw")?.as_f64()?,
                ch: item.get("ch")?.as_f64()?,
                scale_x: item.get("scx").and_then(Value::as_f64).unwrap_or(1.0),
                root_nid: item.get("rootNid")?.as_u64()? as u32,
            })
        })
        .collect()
}

/// Cap composited iframes per screenshot capture so an iframe-flood page
/// cannot trigger unbounded subdocument raster allocations.
const MAX_COMPOSITED_IFRAMES: usize = 32;
/// Hard per-iframe pixel cap (16M pixels = 64 MiB RGBA) matching band_frame_subdoc.
const MAX_IFRAME_COMPOSITE_PIXELS: u64 = 16_777_216;

use diting::diting_js::ops::blit_rgba_clipped;

async fn composite_iframes_rgba(
    engine_session: &str,
    image: &mut DecodedImage,
    whole_document: bool,
    scale: f64,
    origin_css: (f64, f64),
) -> Result<(), String> {
    if !scale.is_finite() || scale <= 0.0 {
        return Ok(());
    }
    let iframes = collect_visible_iframes(engine_session, whole_document).await;
    if iframes.is_empty() {
        return Ok(());
    }
    let bw = image.width as usize;
    let bh = image.height as usize;
    let Some(base_bytes) = bw.checked_mul(bh).and_then(|n| n.checked_mul(4)) else {
        return Ok(());
    };
    if image.rgba.len() < base_bytes {
        return Ok(());
    }
    for ifr in iframes.iter().take(MAX_COMPOSITED_IFRAMES) {
        if !ifr.x.is_finite()
            || !ifr.y.is_finite()
            || !ifr.cw.is_finite()
            || !ifr.ch.is_finite()
            || !ifr.scale_x.is_finite()
            || ifr.cw <= 0.0
            || ifr.ch <= 0.0
        {
            continue;
        }
        let mut eff_scale = ((scale * ifr.scale_x) as f32).clamp(0.1, 4.0);
        let dst_x0 = ((ifr.x - origin_css.0) * scale).round();
        let dst_y0 = ((ifr.y - origin_css.1) * scale).round();
        // Clip the requested iframe CSS extent to what can actually land inside
        // the target image `(bw, bh)`, avoiding multi-gigabyte off-screen rasters.
        let max_vis_w_px = ((bw as f64) - dst_x0).max(0.0);
        let max_vis_h_px = ((bh as f64) - dst_y0).max(0.0);
        let max_vis_cw = (max_vis_w_px / eff_scale as f64).ceil().max(1.0) as f32;
        let max_vis_ch = (max_vis_h_px / eff_scale as f64).ceil().max(1.0) as f32;
        let cw = (ifr.cw as f32).min(max_vis_cw).clamp(1.0, 4096.0);
        let ch = (ifr.ch as f32).min(max_vis_ch).clamp(1.0, 4096.0);
        let est_px =
            ((cw * eff_scale).ceil() as u64).saturating_mul((ch * eff_scale).ceil() as u64);
        if est_px > MAX_IFRAME_COMPOSITE_PIXELS {
            let factor = (MAX_IFRAME_COMPOSITE_PIXELS as f64 / est_px as f64).sqrt();
            eff_scale = (eff_scale as f64 * factor).max(0.1) as f32;
        }
        let approx_w = (cw * eff_scale).ceil() as f64;
        let approx_h = (ch * eff_scale).ceil() as f64;
        if dst_x0 >= bw as f64
            || dst_y0 >= bh as f64
            || dst_x0 + approx_w <= 0.0
            || dst_y0 + approx_h <= 0.0
        {
            continue;
        }
        // Rasterize ONE iframe at a time and blit immediately into the target
        // canvas so at most one iframe RGBA buffer lives in memory at once.
        if let Some((width, height, src_rgba)) =
            send_command(engine_session, |reply| SessionCommand::SubdocRaster {
                root_nid: ifr.root_nid,
                width: cw,
                height: ch,
                scale: eff_scale,
                reply,
            })
            .await
            .ok()
            .flatten()
        {
            let rgba = std::sync::Arc::make_mut(&mut image.rgba);
            blit_rgba_clipped(
                rgba,
                bw,
                bh,
                &src_rgba,
                width as usize,
                height as usize,
                dst_x0 as i64,
                dst_y0 as i64,
            );
        }
    }
    Ok(())
}

pub(super) struct ScreencastSnapshot {
    pub image: DecodedImage,
    pub device_width: f64,
    pub device_height: f64,
    pub scroll_x: f64,
    pub scroll_y: f64,
}

/// Capture the live viewport (with visible iframes composited) as raw RGBA for
/// `Page.startScreencast` — zero intermediate PNG or base64 encoding.
pub(super) async fn capture_viewport_rgba(
    hub: SharedHub,
    session: &str,
    out: &mut Out,
) -> Result<ScreencastSnapshot, Failure> {
    let metrics = forward(
        hub.clone(),
        session,
        "Page.getLayoutMetrics",
        &json!({}),
        out,
    )
    .await?;
    let ratio = forward(
        hub.clone(),
        session,
        "Runtime.evaluate",
        &json!({ "expression": "devicePixelRatio", "returnByValue": true }),
        out,
    )
    .await?;
    let dpr = ratio["result"]["value"]
        .as_f64()
        .filter(|dpr| dpr.is_finite() && *dpr > 0.0)
        .map(|dpr| dpr.clamp(1.0, MAX_SCALE))
        .unwrap_or(1.0);
    let geom = geometry_of(&metrics, dpr);
    let engine_session = {
        let guard = hub.lock().await;
        page_of(&guard, session)?.engine_session.clone()
    };
    let mut image = raster_rgba(&engine_session, false, dpr, None).await?;
    composite_iframes_rgba(&engine_session, &mut image, false, dpr, (0.0, 0.0)).await?;
    Ok(ScreencastSnapshot {
        image,
        device_width: geom.view_width,
        device_height: geom.view_height,
        scroll_x: geom.scroll_x,
        scroll_y: geom.scroll_y,
    })
}

fn encoded(image: DecodedImage, fast: bool) -> Result<String, String> {
    let png = if fast {
        encode_png_rgba_fastest(image.width, image.height, &image.rgba)
    } else {
        encode_png_rgba(image.width, image.height, &image.rgba)
    }
    .map_err(|err| format!("{METHOD}: {err}"))?;
    Ok(STANDARD.encode(png))
}

/// A white image of `cut`'s size.
fn white_base64(cut: &Cut, fast: bool) -> Result<String, String> {
    let byte_len = (cut.width as usize)
        .checked_mul(cut.height as usize)
        .and_then(|n| n.checked_mul(4))
        .filter(|&b| (b / 4) as u64 <= MAX_PIXELS)
        .ok_or_else(|| "Unable to capture screenshot".to_string())?;
    let rgba = vec![255; byte_len];
    encoded(DecodedImage::new(cut.width, cut.height, rgba), fast)
}

/// The part of `image` under `cut`, on a white field of `cut`'s size. What
/// lies past the edge of the capture — of the viewport, or of the document —
/// or before its corner, is white, as in Chrome.
fn cut_out(image: &DecodedImage, cut: &Cut) -> DecodedImage {
    // The columns and rows that start before the capture's corner.
    let (lead_x, lead_y) = (cut.x.min(0).unsigned_abs(), cut.y.min(0).unsigned_abs());
    let (x, y) = (cut.x.max(0) as usize, cut.y.max(0) as usize);
    let width = cut
        .width
        .saturating_sub(lead_x)
        .min(image.width.saturating_sub(x as u32)) as usize;
    let height = cut
        .height
        .saturating_sub(lead_y)
        .min(image.height.saturating_sub(y as u32)) as usize;
    let byte_len = (cut.width as usize)
        .checked_mul(cut.height as usize)
        .and_then(|n| n.checked_mul(4))
        .unwrap_or(0);
    let mut rgba = vec![255; byte_len];
    let copy_bytes = width.saturating_mul(4);
    if copy_bytes > 0 && height > 0 {
        for row in 0..height {
            let from = ((y + row) * image.width as usize + x) * 4;
            let to = ((lead_y as usize + row) * cut.width as usize + lead_x as usize) * 4;
            if from.saturating_add(copy_bytes) <= image.rgba.len()
                && to.saturating_add(copy_bytes) <= rgba.len()
            {
                rgba[to..to + copy_bytes].copy_from_slice(&image.rgba[from..from + copy_bytes]);
            }
        }
    }
    DecodedImage::new(cut.width, cut.height, rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1280×720 window 400px down a 3000px document, on a 2x display.
    fn geometry() -> Geometry {
        Geometry {
            scroll_x: 0.0,
            scroll_y: 400.0,
            view_width: 1280.0,
            view_height: 720.0,
            content_width: 1280.0,
            content_height: 3000.0,
            dpr: 2.0,
        }
    }

    fn clip(x: f64, y: f64, width: f64, height: f64, scale: f64) -> Clip {
        Clip {
            x,
            y,
            width,
            height,
            scale,
        }
    }

    fn cut(x: i32, y: i32, width: u32, height: u32) -> Cut {
        Cut {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn no_clip_is_the_viewport_or_the_document() {
        assert_eq!(plan(&geometry(), None, false), Ok((Take::Viewport, 2.0)));
        assert_eq!(plan(&geometry(), None, true), Ok((Take::Document, 2.0)));
    }

    #[test]
    fn playwrights_viewport_clip_is_the_viewport() {
        let taken = plan(
            &geometry(),
            Some(clip(0.0, 400.0, 1280.0, 720.0, 1.0)),
            true,
        );
        assert_eq!(taken, Ok((Take::Viewport, 2.0)));
    }

    #[test]
    fn a_rect_on_screen_is_cut_from_the_band() {
        let rect = clip(10.5, 450.0, 100.0, 50.0, 1.0);
        // Against the viewport's corner — with the flag too: an on-screen
        // clip always cuts directly from the viewport band.
        let taken = plan(&geometry(), Some(rect), false);
        assert_eq!(taken, Ok((Take::Cut(cut(21, 100, 200, 100), false), 2.0)));
        let taken = plan(&geometry(), Some(rect), true);
        assert_eq!(taken, Ok((Take::Cut(cut(21, 100, 200, 100), false), 2.0)));
    }

    #[test]
    fn a_rect_past_the_viewport_edge() {
        // 400..1120 is the viewport; the rect runs to 1200.
        let rect = clip(10.0, 1000.0, 100.0, 200.0, 1.0);
        let taken = plan(&geometry(), Some(rect), false);
        // From the band: in-viewport rows real, the rest white.
        assert_eq!(taken, Ok((Take::Cut(cut(20, 1200, 200, 400), false), 2.0)));
        let taken = plan(&geometry(), Some(rect), true);
        assert_eq!(taken, Ok((Take::Cut(cut(20, 2000, 200, 400), true), 2.0)));
    }

    #[test]
    fn a_rect_off_the_viewport() {
        // Below it, and above it.
        for (y, from_document) in [
            (2800.0, cut(0, 5600, 2560, 200)),
            (0.0, cut(0, 0, 200, 100)),
        ] {
            let (width, height) = if y == 0.0 {
                (100.0, 50.0)
            } else {
                (1280.0, 100.0)
            };
            let rect = clip(0.0, y, width, height, 1.0);
            let taken = plan(&geometry(), Some(rect), false);
            assert_eq!(
                taken,
                Ok((
                    Take::Plain(cut(0, 0, width as u32 * 2, height as u32 * 2)),
                    2.0
                )),
                "{y} without the document"
            );
            let taken = plan(&geometry(), Some(rect), true);
            assert_eq!(
                taken,
                Ok((Take::Cut(from_document, true), 2.0)),
                "{y} with it"
            );
        }
    }

    #[test]
    fn a_document_sized_rect_is_the_document() {
        let taken = plan(&geometry(), Some(clip(0.0, 0.0, 1280.0, 3000.0, 1.0)), true);
        assert_eq!(taken, Ok((Take::Document, 2.0)));
        // Without the document it is a band cut, white below the viewport.
        let taken = plan(
            &geometry(),
            Some(clip(0.0, 0.0, 1280.0, 3000.0, 1.0)),
            false,
        );
        assert_eq!(taken, Ok((Take::Cut(cut(0, -800, 2560, 6000), false), 2.0)));
    }

    #[test]
    fn a_rect_past_the_document_keeps_its_size() {
        // 50px under the document's end, 120px to its right.
        let taken = plan(
            &geometry(),
            Some(clip(0.0, 2950.0, 1280.0, 100.0, 1.0)),
            true,
        );
        assert_eq!(taken, Ok((Take::Cut(cut(0, 5900, 2560, 200), true), 2.0)));
        let taken = plan(&geometry(), Some(clip(0.0, 0.0, 1400.0, 100.0, 1.0)), true);
        assert_eq!(taken, Ok((Take::Cut(cut(0, 0, 2800, 200), true), 2.0)));
    }

    #[test]
    fn a_rect_starting_left_of_the_document_is_the_viewport_corner() {
        // Blink drops the offset and the scale together: unscaled, from
        // the corner, the document not asked — the y is dropped too.
        for beyond in [false, true] {
            let rect = clip(-50.0, 50.0, 100.0, 100.0, 1.0);
            assert_eq!(
                plan(&geometry(), Some(rect), beyond),
                Ok((Take::Cut(cut(0, 0, 200, 200), false), 2.0)),
                "beyond {beyond}"
            );
        }
        // A hair left of the document is left of it.
        let rect = clip(-0.5, 0.0, 100.0, 100.0, 1.0);
        assert_eq!(
            plan(&geometry(), Some(rect), false),
            Ok((Take::Cut(cut(0, 0, 200, 200), false), 2.0))
        );
        // At 1x a 2× clip is still the corner unscaled: 100 × 2 CSS
        // pixels of it.
        let mut at_1x = geometry();
        at_1x.dpr = 1.0;
        assert_eq!(
            plan(&at_1x, Some(clip(-0.5, 400.0, 100.0, 100.0, 2.0)), false),
            Ok((Take::Cut(cut(0, 0, 200, 200), false), 1.0))
        );
    }

    #[test]
    fn a_clip_lands_on_the_pixels_chrome_lands_on() {
        // Chrome 158, measured: each edge rounds on its own — half a pixel
        // away from zero — and is never under one pixel. (The test module's
        // own `cut` builds a rect; this is the module's rule.)
        let corner = |x, y, width, height, scale| super::cut(x, y, width, height, scale);
        for ((width, height, scale), taken) in [
            ((10.25, 10.25, 1.0), cut(0, 0, 10, 10)),
            ((10.3, 10.3, 1.0), cut(0, 0, 10, 10)),
            ((0.49, 10.0, 1.0), cut(0, 0, 1, 10)),
            ((10.0, 10.0, 1.5), cut(0, 0, 15, 15)),
            ((10.25, 10.25, 2.0), cut(0, 0, 21, 21)),
            ((0.49, 10.0, 2.0), cut(0, 0, 1, 20)),
            ((100_000.4, 10.0, 2.0), cut(0, 0, 200_001, 20)),
            ((10.0, 10.0, 3.0), cut(0, 0, 30, 30)),
        ] {
            assert_eq!(
                corner(0.0, 0.0, width, height, scale),
                taken,
                "{width} at {scale}"
            );
        }
        // The corner lands the same way.
        assert_eq!(corner(0.25, 2.25, 4.0, 2.0, 2.0), cut(1, 5, 8, 4));
        assert_eq!(corner(0.6, -0.5, 10.0, 10.0, 1.0), cut(1, -1, 10, 10));
    }

    #[test]
    fn a_rect_partly_above_the_viewport_is_white_there() {
        // 350..450 against a viewport that starts at 400: the top half has
        // nothing under it.
        let taken = plan(
            &geometry(),
            Some(clip(0.0, 350.0, 100.0, 100.0, 1.0)),
            false,
        );
        assert_eq!(taken, Ok((Take::Cut(cut(0, -100, 200, 200), false), 2.0)));
    }

    #[test]
    fn css_scale_is_one_pixel_per_css_pixel() {
        // Playwright's `scale: "css"`: clip.scale is 1 / devicePixelRatio.
        let taken = plan(
            &geometry(),
            Some(clip(0.0, 400.0, 1280.0, 720.0, 0.5)),
            false,
        );
        assert_eq!(taken, Ok((Take::Viewport, 1.0)));
        let taken = plan(
            &geometry(),
            Some(clip(10.0, 450.0, 100.0, 50.0, 0.5)),
            false,
        );
        assert_eq!(taken, Ok((Take::Cut(cut(10, 50, 100, 50), false), 1.0)));
    }

    #[test]
    fn what_has_no_raster_is_refused() {
        for (dpr, scale) in [(1.0, 0.5), (2.0, 2.0)] {
            let mut geometry = geometry();
            geometry.dpr = dpr;
            let refused = plan(&geometry, Some(clip(0.0, 450.0, 100.0, 50.0, scale)), false);
            assert!(
                refused.unwrap_err().contains("not supported"),
                "{dpr} {scale}"
            );
        }
        // A clip a hair wide is a pixel wide — what Chrome answers too.
        let taken = plan(&geometry(), Some(clip(0.0, 450.0, 1e-9, 50.0, 1.0)), false);
        assert_eq!(taken, Ok((Take::Cut(cut(0, 100, 1, 100), false), 2.0)));
        // A rect nothing bounds — the padding is an image of its size.
        let refused = plan(
            &geometry(),
            Some(clip(0.0, 450.0, 100_000.0, 100_000.0, 1.0)),
            false,
        );
        assert_eq!(refused.unwrap_err(), "Unable to capture screenshot");
        // Chrome's words for a field left out.
        for clip in [
            serde_json::json!({ "x": 0, "y": 0, "width": 10 }),
            serde_json::json!({ "x": 0, "y": 0, "width": 10, "height": 10 }),
            serde_json::json!({ "x": 0, "y": 0, "width": 10, "height": 10, "scale": "1" }),
        ] {
            assert_eq!(
                clip_of(&clip),
                Err(Failure::Invalid("Invalid parameters".to_string()))
            );
        }
        let refused =
            clip_of(&serde_json::json!({ "x": 0, "y": 0, "width": 10, "height": 10, "scale": 0 }));
        assert_eq!(
            refused,
            Err(Failure::Refused(
                "Page.captureScreenshot: clip needs a positive scale and sizes from 0 up"
                    .to_string()
            ))
        );
    }

    /// Four columns × three rows; pixel (x, y) is `x + 10 * y` in red, the
    /// rest zero.
    fn image() -> DecodedImage {
        let mut rgba = Vec::new();
        for y in 0..3 {
            for x in 0..4u8 {
                rgba.extend_from_slice(&[x + 10 * y, 0, 0, 0]);
            }
        }
        DecodedImage::new(4, 3, rgba)
    }

    fn pixel(image: &DecodedImage, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * image.width + x) * 4) as usize;
        image.rgba[at..at + 4].try_into().unwrap()
    }

    #[test]
    fn cut_out_takes_the_rect_and_only_the_rect() {
        let taken = cut_out(&image(), &cut(1, 1, 2, 2));
        assert_eq!((taken.width, taken.height), (2, 2));
        assert_eq!(pixel(&taken, 0, 0), [11, 0, 0, 0]);
        assert_eq!(pixel(&taken, 1, 0), [12, 0, 0, 0]);
        assert_eq!(pixel(&taken, 0, 1), [21, 0, 0, 0]);
        assert_eq!(pixel(&taken, 1, 1), [22, 0, 0, 0]);
    }

    #[test]
    fn cut_out_fills_what_lies_past_the_capture_with_white() {
        const WHITE: [u8; 4] = [255; 4];
        // Past the right and bottom edges.
        let taken = cut_out(&image(), &cut(3, 2, 5, 5));
        assert_eq!((taken.width, taken.height), (5, 5));
        assert_eq!(pixel(&taken, 0, 0), [23, 0, 0, 0]);
        assert_eq!(pixel(&taken, 1, 0), WHITE);
        assert_eq!(pixel(&taken, 0, 1), WHITE);
        assert_eq!(pixel(&taken, 4, 4), WHITE);
        // Before the capture's corner: the top row of a rect that starts
        // one row above it.
        let taken = cut_out(&image(), &cut(0, -1, 2, 2));
        assert_eq!((taken.width, taken.height), (2, 2));
        assert_eq!(pixel(&taken, 0, 0), WHITE);
        assert_eq!(pixel(&taken, 1, 0), WHITE);
        assert_eq!(pixel(&taken, 0, 1), [0, 0, 0, 0]);
        assert_eq!(pixel(&taken, 1, 1), [1, 0, 0, 0]);
        // Under none of it (including far past right/left edge on full-height cuts,
        // which previously panicked with slice start > len).
        for rect in [
            cut(4, 0, 2, 2),
            cut(5, 0, 2, 3),
            cut(-5, 0, 2, 3),
            cut(0, 3, 2, 2),
            cut(9, 9, 2, 2),
        ] {
            let taken = cut_out(&image(), &rect);
            assert_eq!((taken.width, taken.height), (rect.width, rect.height));
            assert!(taken.rgba.chunks(4).all(|pixel| pixel == WHITE), "{rect:?}");
        }
    }

    #[test]
    fn round50_blit_rgba_clipped_handles_extreme_offsets_and_short_buffers() {
        let mut dst = vec![0u8; 4 * 4 * 4];
        let src = vec![255u8; 2 * 2 * 4];
        // Extreme i64 offsets must not overflow or panic.
        blit_rgba_clipped(&mut dst, 4, 4, &src, 2, 2, i64::MAX, i64::MAX);
        blit_rgba_clipped(&mut dst, 4, 4, &src, 2, 2, i64::MIN, i64::MIN);
        assert!(dst.iter().all(|&b| b == 0));
        // Partial overlap at (-1, -1) copies only pixel (1,1) of src into (0,0) of dst.
        blit_rgba_clipped(&mut dst, 4, 4, &src, 2, 2, -1, -1);
        assert_eq!(&dst[0..4], &[255, 255, 255, 255]);
        assert_eq!(&dst[4..8], &[0, 0, 0, 0]);
        // Short src buffer is ignored instead of panicking.
        blit_rgba_clipped(&mut dst, 4, 4, &[1, 2, 3], 2, 2, 0, 0);
    }
}
