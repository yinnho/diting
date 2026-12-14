//! CDP `Page.getAppManifest` implementation with `Network.*` (`Manifest`)
//! lifecycle emission, W3C Web App Manifest parsing, CSS color normalization,
//! `manifestId` validation, and document-level caching invalidated by
//! `<link rel~=manifest>` `href`/`rel` mutations.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde_json::{json, Map, Value};

use super::params::optional_string;
use super::{ok, page_of, page_of_mut, Failure, Out, SharedHub};
use crate::session::{send_command, SessionCommand};

#[derive(Clone, Debug)]
pub(super) struct CachedManifest {
    pub loader: u64,
    pub href: String,
    pub rev: u64,
    pub response: Value,
}

const MANIFEST_LINK_PROBE_JS: &str = r#"(function(){
  if (!globalThis.__diting_manifest_watch) {
    globalThis.__diting_manifest_watch = true;
    globalThis.__diting_manifest_rev = 0;
    var bump = function(el, name) {
      if (!el || !el.tagName || el.tagName.toUpperCase() !== 'LINK') return;
      var k = String(name || '').toLowerCase();
      if (k === 'href' || k === 'rel') {
        globalThis.__diting_manifest_rev = (globalThis.__diting_manifest_rev || 0) + 1;
      }
    };
    if (typeof Element !== 'undefined' && Element.prototype) {
      var origSet = Element.prototype.setAttribute;
      if (typeof origSet === 'function' && !origSet.__diting_mw) {
        var setFn = function(name, value) {
          bump(this, name);
          return origSet.apply(this, arguments);
        };
        setFn.__diting_mw = true;
        Element.prototype.setAttribute = setFn;
      }
      var origRem = Element.prototype.removeAttribute;
      if (typeof origRem === 'function' && !origRem.__diting_mw) {
        var remFn = function(name) {
          bump(this, name);
          return origRem.apply(this, arguments);
        };
        remFn.__diting_mw = true;
        Element.prototype.removeAttribute = remFn;
      }
    }
  }
  var links = document.querySelectorAll('link[rel]');
  var found = null;
  for (var i = 0; i < links.length; i++) {
    var rel = String(links[i].getAttribute('rel') || '').toLowerCase().trim().split(/\s+/);
    if (rel.indexOf('manifest') !== -1) {
      found = links[i];
      break;
    }
  }
  var rev = globalThis.__diting_manifest_rev || 0;
  var pageUrl = (typeof location !== 'undefined' && location.href) ? location.href : '';
  if (!found) return JSON.stringify({ href: '', rev: rev, pageUrl: pageUrl });
  var rawHref = found.getAttribute('href');
  if (rawHref === null || rawHref.trim() === '') {
    return JSON.stringify({ href: '', rev: rev, pageUrl: pageUrl });
  }
  var resolved = rawHref;
  try { resolved = new URL(rawHref, document.baseURI || pageUrl).href; } catch(e) {}
  return JSON.stringify({ href: resolved, rev: rev, pageUrl: pageUrl });
})()"#;

pub(super) async fn handle_get_app_manifest(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let expected_manifest_id = optional_string(params, "manifestId")?.map(str::to_string);
    let (engine, page_url_fallback, loader, local) = {
        let guard = hub.lock().await;
        let page = page_of(&guard, session)?;
        let local = guard.sessions.get(session).map(|s| s.client).unwrap_or(0);
        (
            page.engine_session.clone(),
            page.url.clone(),
            page.loader,
            local,
        )
    };

    let probe_raw = send_command(&engine, |reply| SessionCommand::Eval {
        script: MANIFEST_LINK_PROBE_JS.to_string(),
        timeout_ms: None,
        reply,
    })
    .await
    .ok()
    .and_then(|v| v.as_str().map(str::to_string))
    .unwrap_or_default();
    let probe: Value = serde_json::from_str(&probe_raw).unwrap_or_else(|_| json!({}));
    let href = probe
        .get("href")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let rev = probe.get("rev").and_then(Value::as_u64).unwrap_or(0);
    let page_url = probe
        .get("pageUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(page_url_fallback);

    if href.is_empty() {
        {
            let mut guard = hub.lock().await;
            if let Ok(page) = page_of_mut(&mut guard, session) {
                page.manifest_cache = None;
            }
        }
        let body = implicit_manifest_response("", &page_url);
        validate_manifest_id(&body, expected_manifest_id.as_deref())?;
        return Ok(Out::from_frames(vec![ok(id, Some(session), body)]));
    }

    // Check document-level manifest cache.
    {
        let guard = hub.lock().await;
        if let Ok(page) = page_of(&guard, session) {
            if let Some(ref cached) = page.manifest_cache {
                if cached.loader == loader && cached.href == href && cached.rev == rev {
                    validate_manifest_id(&cached.response, expected_manifest_id.as_deref())?;
                    return Ok(Out::from_frames(vec![ok(
                        id,
                        Some(session),
                        cached.response.clone(),
                    )]));
                }
            }
        }
    }

    let mut out = Out::default();

    // Handle `data:` manifest URLs directly without network transport.
    if href.to_ascii_lowercase().starts_with("data:") {
        let Some(bytes) = decode_data_url(&href) else {
            let body = json!({
                "url": href,
                "errors": [{
                    "message": "Manifest: failed to decode data URL.",
                    "critical": 1,
                    "line": 1,
                    "column": 1,
                }]
            });
            out.frames.push(ok(id, Some(session), body));
            return Ok(out);
        };
        let raw = String::from_utf8_lossy(&bytes).into_owned();
        let body = match build_explicit_manifest(&href, &raw, &page_url, true) {
            Ok(resp) => {
                let mut guard = hub.lock().await;
                if let Ok(page) = page_of_mut(&mut guard, session) {
                    page.manifest_cache = Some(CachedManifest {
                        loader,
                        href: href.clone(),
                        rev,
                        response: resp.clone(),
                    });
                }
                resp
            }
            Err((msg, line, col)) => json!({
                "url": href,
                "errors": [{
                    "message": msg,
                    "critical": 1,
                    "line": line,
                    "column": col,
                }]
            }),
        };
        validate_manifest_id(&body, expected_manifest_id.as_deref())?;
        out.frames.push(ok(id, Some(session), body));
        return Ok(out);
    }

    // Fetch over HTTP(S) and emit the `Manifest` Network lifecycle before replying.
    let fetched = send_command(&engine, |reply| SessionCommand::LoadAppManifest {
        url: href.clone(),
        reply,
    })
    .await;

    let (final_url, status, bytes, row) = match fetched {
        Ok((final_url, status, _hdrs, bytes, row)) => (final_url, status, bytes, row),
        Err(err) => {
            let body = json!({
                "url": href,
                "errors": [{
                    "message": format!("Manifest: failed to fetch ({err})."),
                    "critical": 1,
                    "line": 0,
                    "column": 0,
                }]
            });
            out.frames.push(ok(id, Some(session), body));
            return Ok(out);
        }
    };

    if let Some(row) = row {
        let guard = hub.lock().await;
        if let Ok(page) = page_of(&guard, session) {
            super::network_events::network_frames(&guard, local, page, &[row], &mut out);
        }
    }

    if !(200..300).contains(&status) {
        let body = implicit_manifest_response(&final_url, &page_url);
        validate_manifest_id(&body, expected_manifest_id.as_deref())?;
        out.frames.push(ok(id, Some(session), body));
        return Ok(out);
    }

    let raw = String::from_utf8_lossy(&bytes).into_owned();
    let body = match build_explicit_manifest(&final_url, &raw, &page_url, false) {
        Ok(resp) => {
            let mut guard = hub.lock().await;
            if let Ok(page) = page_of_mut(&mut guard, session) {
                page.manifest_cache = Some(CachedManifest {
                    loader,
                    href: href.clone(),
                    rev,
                    response: resp.clone(),
                });
            }
            resp
        }
        Err((msg, line, col)) => json!({
            "url": final_url,
            "errors": [{
                "message": msg,
                "critical": 1,
                "line": line,
                "column": col,
            }]
        }),
    };

    validate_manifest_id(&body, expected_manifest_id.as_deref())?;
    out.frames.push(ok(id, Some(session), body));
    Ok(out)
}

fn validate_manifest_id(body: &Value, expected: Option<&str>) -> Result<(), Failure> {
    let Some(expected) = expected.filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let actual = body
        .get("manifest")
        .and_then(|m| m.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if actual != expected {
        return Err(Failure::Refused(format!(
            "Manifest Id {actual} does not match the input {expected}"
        )));
    }
    Ok(())
}

fn implicit_manifest_response(url_field: &str, page_url: &str) -> Value {
    let scope = default_scope_for(page_url);
    let id_url = strip_fragment(page_url);
    json!({
        "url": url_field,
        "errors": [],
        "data": "",
        "parsed": {
            "scope": scope,
        },
        "manifest": {
            "display": "kUndefined",
            "id": id_url,
            "orientation": "DEFAULT",
            "preferRelatedApplications": false,
            "scope": scope,
            "startUrl": page_url,
        }
    })
}

fn build_explicit_manifest(
    final_url: &str,
    raw: &str,
    page_url: &str,
    is_data_url: bool,
) -> Result<Value, (String, usize, usize)> {
    let parsed_json: Value =
        serde_json::from_str(raw).map_err(|e| (format!("Manifest: {e}"), e.line(), e.column()))?;
    let Some(obj) = parsed_json.as_object() else {
        return Err((
            "Manifest: root value must be a JSON object.".to_string(),
            1,
            1,
        ));
    };

    // Per Chromium's ManifestParser, `data:` URLs are non-hierarchical so
    // relative `start_url`/`scope`/`icons` cannot resolve against them and fall
    // back to the document URL / default scope (or are omitted for icons).
    let base_url = if is_data_url {
        url::Url::parse(final_url).ok()
    } else {
        url::Url::parse(final_url)
            .ok()
            .or_else(|| url::Url::parse(page_url).ok())
    };
    let page_parsed = url::Url::parse(page_url).ok();

    let start_url = obj
        .get("start_url")
        .and_then(Value::as_str)
        .and_then(|s| base_url.as_ref().and_then(|b| b.join(s).ok()))
        .filter(|u| match &page_parsed {
            Some(p) if matches!(p.scheme(), "http" | "https") => u.origin() == p.origin(),
            _ => true,
        })
        .map(|u| u.to_string())
        .unwrap_or_else(|| page_url.to_string());

    let start_parsed = url::Url::parse(&start_url).ok();
    let id_origin_base = start_parsed
        .as_ref()
        .and_then(|u| url::Url::parse(&format!("{}/", u.origin().ascii_serialization())).ok());

    let manifest_id = obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .and_then(|s| id_origin_base.as_ref().and_then(|b| b.join(s).ok()))
        .filter(|u| match &start_parsed {
            Some(s) if matches!(s.scheme(), "http" | "https") => u.origin() == s.origin(),
            _ => true,
        })
        .map(|mut u| {
            u.set_fragment(None);
            u.to_string()
        })
        .unwrap_or_else(|| strip_fragment(&start_url));

    let scope = obj
        .get("scope")
        .and_then(Value::as_str)
        .and_then(|s| base_url.as_ref().and_then(|b| b.join(s).ok()))
        .filter(|u| match &start_parsed {
            Some(s) if matches!(s.scheme(), "http" | "https") => u.origin() == s.origin(),
            _ => true,
        })
        .map(|mut u| {
            u.set_fragment(None);
            u.set_query(None);
            u.to_string()
        })
        .unwrap_or_else(|| default_scope_for(&start_url));

    let display = obj
        .get("display")
        .and_then(Value::as_str)
        .and_then(map_display_enum)
        .unwrap_or("kUndefined");

    let display_overrides: Vec<&'static str> = obj
        .get("display_override")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().and_then(map_display_enum))
                .collect()
        })
        .unwrap_or_default();

    let orientation = obj
        .get("orientation")
        .and_then(Value::as_str)
        .and_then(map_orientation_enum)
        .unwrap_or("DEFAULT");

    let prefer_related = obj
        .get("prefer_related_applications")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut manifest = Map::new();
    if let Some(name) = obj.get("name").and_then(Value::as_str) {
        manifest.insert("name".into(), json!(name));
    }
    if let Some(short_name) = obj.get("short_name").and_then(Value::as_str) {
        manifest.insert("shortName".into(), json!(short_name));
    }
    if let Some(desc) = obj.get("description").and_then(Value::as_str) {
        manifest.insert("description".into(), json!(desc));
    }
    manifest.insert("id".into(), json!(manifest_id));
    manifest.insert("startUrl".into(), json!(start_url));
    manifest.insert("scope".into(), json!(scope));
    manifest.insert("display".into(), json!(display));
    if !display_overrides.is_empty() {
        manifest.insert("displayOverrides".into(), json!(display_overrides));
    }
    manifest.insert("orientation".into(), json!(orientation));
    manifest.insert("preferRelatedApplications".into(), json!(prefer_related));
    if let Some(bg) = obj
        .get("background_color")
        .and_then(Value::as_str)
        .and_then(parse_css_color_to_rgba)
    {
        manifest.insert("backgroundColor".into(), json!(bg));
    }
    if let Some(tc) = obj
        .get("theme_color")
        .and_then(Value::as_str)
        .and_then(parse_css_color_to_rgba)
    {
        manifest.insert("themeColor".into(), json!(tc));
    }

    if let Some(icons_arr) = obj.get("icons").and_then(Value::as_array) {
        let icons: Vec<Value> = icons_arr
            .iter()
            .filter_map(|item| {
                let src = item.get("src").and_then(Value::as_str)?;
                let resolved = base_url
                    .as_ref()
                    .and_then(|b| b.join(src).ok())
                    .map(|u| u.to_string())?;
                let mut entry = Map::new();
                entry.insert("url".into(), json!(resolved));
                if let Some(sizes) = item.get("sizes").and_then(Value::as_str) {
                    entry.insert("sizes".into(), json!(sizes));
                }
                if let Some(ty) = item.get("type").and_then(Value::as_str) {
                    entry.insert("type".into(), json!(ty));
                }
                Some(Value::Object(entry))
            })
            .collect();
        if !icons.is_empty() {
            manifest.insert("icons".into(), Value::Array(icons));
        }
    }

    if let Some(shortcuts_arr) = obj.get("shortcuts").and_then(Value::as_array) {
        let shortcuts: Vec<Value> = shortcuts_arr
            .iter()
            .filter_map(|item| {
                let name = item.get("name").and_then(Value::as_str)?;
                let raw_u = item.get("url").and_then(Value::as_str)?;
                let resolved = base_url
                    .as_ref()
                    .and_then(|b| b.join(raw_u).ok())
                    .map(|u| u.to_string())?;
                Some(json!({ "name": name, "url": resolved }))
            })
            .collect();
        if !shortcuts.is_empty() {
            manifest.insert("shortcuts".into(), Value::Array(shortcuts));
        }
    }

    if let Some(rel_arr) = obj.get("related_applications").and_then(Value::as_array) {
        let rels: Vec<Value> = rel_arr
            .iter()
            .filter_map(|item| {
                let mut entry = Map::new();
                if let Some(p) = item.get("platform").and_then(Value::as_str) {
                    entry.insert("platform".into(), json!(p));
                }
                if let Some(u) = item.get("url").and_then(Value::as_str) {
                    entry.insert("url".into(), json!(u));
                }
                if let Some(id_str) = item.get("id").and_then(Value::as_str) {
                    entry.insert("id".into(), json!(id_str));
                }
                (!entry.is_empty()).then_some(Value::Object(entry))
            })
            .collect();
        if !rels.is_empty() {
            manifest.insert("relatedApplications".into(), Value::Array(rels));
        }
    }

    if let Some(proto_arr) = obj.get("protocol_handlers").and_then(Value::as_array) {
        let protos: Vec<Value> = proto_arr
            .iter()
            .filter_map(|item| {
                let proto = item.get("protocol").and_then(Value::as_str)?;
                let raw_u = item.get("url").and_then(Value::as_str)?;
                let resolved = base_url
                    .as_ref()
                    .and_then(|b| b.join(raw_u).ok())
                    .map(|u| u.to_string())
                    .unwrap_or_else(|| raw_u.to_string());
                Some(json!({ "protocol": proto, "url": resolved }))
            })
            .collect();
        if !protos.is_empty() {
            manifest.insert("protocolHandlers".into(), Value::Array(protos));
        }
    }

    Ok(json!({
        "url": final_url,
        "errors": [],
        "data": raw,
        "parsed": {
            "scope": scope,
        },
        "manifest": Value::Object(manifest),
    }))
}

fn default_scope_for(page_url: &str) -> String {
    url::Url::parse(page_url)
        .ok()
        .and_then(|u| u.join("./").ok())
        .map(|u| u.to_string())
        .unwrap_or_else(|| "/".to_string())
}

fn strip_fragment(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(mut u) => {
            u.set_fragment(None);
            u.to_string()
        }
        Err(_) => raw.split('#').next().unwrap_or(raw).to_string(),
    }
}

fn map_display_enum(s: &str) -> Option<&'static str> {
    match s.trim().to_ascii_lowercase().as_str() {
        "browser" => Some("kBrowser"),
        "minimal-ui" => Some("kMinimalUi"),
        "standalone" => Some("kStandalone"),
        "fullscreen" => Some("kFullscreen"),
        "window-controls-overlay" => Some("kWindowControlsOverlay"),
        "tabbed" => Some("kTabbed"),
        "borderless" => Some("kBorderless"),
        "picture-in-picture" => Some("kPictureInPicture"),
        _ => None,
    }
}

fn map_orientation_enum(s: &str) -> Option<&'static str> {
    match s.trim().to_ascii_lowercase().as_str() {
        "any" => Some("ANY"),
        "natural" => Some("NATURAL"),
        "landscape" => Some("LANDSCAPE"),
        "portrait" => Some("PORTRAIT"),
        "portrait-primary" => Some("PORTRAIT_PRIMARY"),
        "portrait-secondary" => Some("PORTRAIT_SECONDARY"),
        "landscape-primary" => Some("LANDSCAPE_PRIMARY"),
        "landscape-secondary" => Some("LANDSCAPE_SECONDARY"),
        _ => None,
    }
}

fn parse_css_color_to_rgba(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(hex) = s.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let (r, g, b, a) = match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                (r, g, b, 255u8)
            }
            4 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                let a = u8::from_str_radix(&hex[3..4], 16).ok()? * 17;
                (r, g, b, a)
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                (r, g, b, 255u8)
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                (r, g, b, a)
            }
            _ => return None,
        };
        return Some(format_rgba(r, g, b, a));
    }
    if let Some(inner) = s
        .strip_prefix("rgb(")
        .or_else(|| s.strip_prefix("rgba("))
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() == 3 || parts.len() == 4 {
            let r = parts[0].parse::<u8>().ok()?;
            let g = parts[1].parse::<u8>().ok()?;
            let b = parts[2].parse::<u8>().ok()?;
            let a = if parts.len() == 4 {
                let af = parts[3]
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())?
                    .clamp(0.0, 1.0);
                (af * 255.0).round() as u8
            } else {
                255
            };
            return Some(format_rgba(r, g, b, a));
        }
    }
    let named = match s.as_str() {
        "black" => (0, 0, 0, 255),
        "white" => (255, 255, 255, 255),
        "red" => (255, 0, 0, 255),
        "lime" => (0, 255, 0, 255),
        "green" => (0, 128, 0, 255),
        "blue" => (0, 0, 255, 255),
        "yellow" => (255, 255, 0, 255),
        "cyan" | "aqua" => (0, 255, 255, 255),
        "magenta" | "fuchsia" => (255, 0, 255, 255),
        "silver" => (192, 192, 192, 255),
        "gray" | "grey" => (128, 128, 128, 255),
        "maroon" => (128, 0, 0, 255),
        "olive" => (128, 128, 0, 255),
        "purple" => (128, 0, 128, 255),
        "teal" => (0, 128, 128, 255),
        "navy" => (0, 0, 128, 255),
        "orange" => (255, 165, 0, 255),
        "transparent" => (0, 0, 0, 0),
        _ => return None,
    };
    Some(format_rgba(named.0, named.1, named.2, named.3))
}

fn format_rgba(r: u8, g: u8, b: u8, a: u8) -> String {
    if a == 255 {
        format!("rgba({r},{g},{b},1)")
    } else if a == 0 {
        format!("rgba({r},{g},{b},0)")
    } else {
        let af = f64::from(a) / 255.0;
        format!("rgba({r},{g},{b},{af})")
    }
}

const MAX_MANIFEST_DATA_URL_BYTES: usize = 4 * 1024 * 1024;

fn decode_data_url(raw: &str) -> Option<Vec<u8>> {
    let rest = raw.get(5..)?;
    let (meta, payload) = rest.split_once(',')?;
    if meta
        .split(';')
        .any(|part| part.trim().eq_ignore_ascii_case("base64"))
    {
        if payload.len() > MAX_MANIFEST_DATA_URL_BYTES.saturating_mul(2) {
            return None;
        }
        let cleaned: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
        if cleaned.len() / 4 * 3 > MAX_MANIFEST_DATA_URL_BYTES {
            return None;
        }
        let decoded = BASE64.decode(cleaned.as_bytes()).ok()?;
        (decoded.len() <= MAX_MANIFEST_DATA_URL_BYTES).then_some(decoded)
    } else {
        if payload.len() > MAX_MANIFEST_DATA_URL_BYTES.saturating_mul(3) {
            return None;
        }
        let decoded = diting::percent_decode_bytes(payload);
        (decoded.len() <= MAX_MANIFEST_DATA_URL_BYTES).then_some(decoded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_css_color_handles_multibyte_hex_and_nonfinite_alpha() {
        for bad in ["#中", "#🔥", "#中文", "#🔥🔥", "rgba(1, 2, 3, NaN)"] {
            assert_eq!(parse_css_color_to_rgba(bad), None, "bad={bad:?}");
        }
        assert_eq!(
            parse_css_color_to_rgba("#0f8").as_deref(),
            Some("rgba(0,255,136,1)")
        );
    }

    #[test]
    fn round59_manifest_data_url_caps_oversized_payloads() {
        let huge = format!(
            "data:application/manifest+json;base64,{}",
            "A".repeat(MAX_MANIFEST_DATA_URL_BYTES * 2 + 8)
        );
        assert!(decode_data_url(&huge).is_none());
        let ok = decode_data_url("data:application/manifest+json;base64,e30=").unwrap();
        assert_eq!(ok, b"{}");
    }
}
