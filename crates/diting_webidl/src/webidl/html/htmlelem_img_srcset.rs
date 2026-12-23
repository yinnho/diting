//! Responsive HTML §4.8.4.3.6–7 `<picture>` / `<source>` / `srcset` / `sizes`
//! image source selection, `currentSrc` updates, `loading="lazy"` viewport
//! triggers, and iframe resize environment-change reactions.

use v8::Local;

use super::htmlelem_img_win::{
    attach_img_state_impl, img_owner_iframe_doc, trigger_img_load, PRIV_IMG_STATE,
};
use crate::webidl::core::v8_util::{
    as_obj, idx_obj, priv_get, prop_bool, prop_fn, prop_obj, prop_to_str, prop_u32, set_prop_bool,
    set_prop_str,
};
use crate::webidl::fetch::blob_form::{call_method, v8_str};
use crate::webidl::svg::svg_values::{el_get_attr, get_num};

fn is_supported_img_mime(raw: &str) -> bool {
    let essence = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    essence.is_empty()
        || matches!(
            essence.as_str(),
            "image/png"
                | "image/jpeg"
                | "image/jpg"
                | "image/gif"
                | "image/webp"
                | "image/avif"
                | "image/svg+xml"
                | "image/bmp"
                | "image/x-icon"
                | "image/vnd.microsoft.icon"
                | "image/apng"
        )
}

fn parse_px_len(raw: &str, vw: f64) -> Option<f64> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(n) = s.strip_suffix("px") {
        n.trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
    } else if let Some(n) = s.strip_suffix("vw") {
        n.trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v * vw / 100.0)
    } else if let Some(n) = s.strip_suffix("em").or_else(|| s.strip_suffix("rem")) {
        n.trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v * 16.0)
    } else {
        s.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)
    }
}

fn eval_simple_media_width(media: &str, vw: f64) -> Option<bool> {
    let m = media.trim().to_ascii_lowercase();
    if m.is_empty() || m == "all" || m == "screen" {
        return Some(true);
    }
    if m == "print" {
        return Some(false);
    }
    let mut matched_any_clause = false;
    for part in m.split("and") {
        let p = part
            .trim()
            .trim_start_matches('(')
            .trim_end_matches(')')
            .trim();
        if p.is_empty() || p == "all" || p == "screen" {
            continue;
        }
        if let Some((k, v)) = p.split_once(':') {
            let k = k.trim();
            let v = v.trim();
            if k == "min-width" {
                let lim = parse_px_len(v, vw)?;
                matched_any_clause = true;
                if vw < lim {
                    return Some(false);
                }
            } else if k == "max-width" {
                let lim = parse_px_len(v, vw)?;
                matched_any_clause = true;
                if vw > lim {
                    return Some(false);
                }
            } else {
                return None;
            }
        } else {
            return None;
        }
    }
    matched_any_clause.then_some(true)
}

fn parse_srcset_candidates(srcset: &str) -> Vec<(String, Option<f64>, Option<f64>)> {
    let bytes = srcset.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < len {
        while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= len {
            break;
        }
        let u_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut url = srcset[u_start..i].to_string();
        let mut width: Option<f64> = None;
        let mut density: Option<f64> = None;
        let mut valid = true;
        if url.ends_with(',') {
            while url.ends_with(',') {
                url.pop();
            }
        } else {
            let mut paren_depth = 0usize;
            let d_start = i;
            while i < len {
                let b = bytes[i];
                if b == b'(' {
                    paren_depth += 1;
                } else if b == b')' {
                    paren_depth = paren_depth.saturating_sub(1);
                } else if b == b',' && paren_depth == 0 {
                    break;
                }
                i += 1;
            }
            let desc = srcset[d_start..i].trim();
            if !desc.is_empty() {
                for tok in desc.split_ascii_whitespace() {
                    if let Some(ws) = tok.strip_suffix('w') {
                        if width.is_some() || density.is_some() {
                            valid = false;
                        } else if let Ok(w) = ws.parse::<f64>() {
                            if w.is_finite() && w > 0.0 {
                                width = Some(w);
                            } else {
                                valid = false;
                            }
                        } else {
                            valid = false;
                        }
                    } else if let Some(xs) = tok.strip_suffix('x') {
                        if width.is_some() || density.is_some() {
                            valid = false;
                        } else if let Ok(x) = xs.parse::<f64>() {
                            if x.is_finite() && x > 0.0 {
                                density = Some(x);
                            } else {
                                valid = false;
                            }
                        } else {
                            valid = false;
                        }
                    } else {
                        valid = false;
                    }
                }
            }
            if i < len && bytes[i] == b',' {
                i += 1;
            }
        }
        if valid && !url.is_empty() {
            out.push((url, width, density));
        }
    }
    out
}

/// HTML §4.8.4.3.6 image candidate selection from a `srcset`, optional `sizes`,
/// optional fallback `src`, viewport width, and device pixel ratio.
pub fn select_srcset_candidate(
    srcset: Option<&str>,
    sizes: Option<&str>,
    fallback_src: Option<&str>,
    viewport_w: f64,
    dpr: f64,
) -> Option<String> {
    let mut cands = srcset.map(parse_srcset_candidates).unwrap_or_default();
    let has_w = cands.iter().any(|(_, w, _)| w.is_some());
    let has_1x = cands
        .iter()
        .any(|(_, w, d)| w.is_none() && d.unwrap_or(1.0) == 1.0);
    if !has_w && !has_1x {
        if let Some(src) = fallback_src.map(str::trim).filter(|s| !s.is_empty()) {
            cands.push((src.to_string(), None, Some(1.0)));
        }
    }
    if cands.is_empty() {
        return fallback_src
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    let source_size = sizes
        .and_then(|s| s.split(',').next_back())
        .and_then(|s| parse_px_len(s, viewport_w))
        .unwrap_or(viewport_w.max(1.0));
    let mut scored: Vec<(f64, String)> = cands
        .into_iter()
        .map(|(u, w, d)| {
            let eff = match (w, d) {
                (Some(wv), _) => wv / source_size,
                (None, Some(dv)) => dv,
                (None, None) => 1.0,
            };
            (eff, u)
        })
        .collect();
    scored.sort_by(|a, b| a.0.total_cmp(&b.0));
    scored
        .iter()
        .find(|(d, _)| *d >= dpr)
        .or_else(|| scored.last())
        .map(|(_, u)| u.clone())
}

fn img_viewport_width(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
) -> f64 {
    if let Some(idoc) = img_owner_iframe_doc(scope, img) {
        if let Some(iel) = prop_obj(scope, idoc, "_iframeEl") {
            if let Some(st_o) = prop_obj(scope, iel, "style") {
                if let Some(w_s) = prop_to_str(scope, st_o, "width") {
                    if let Some(px) = parse_px_len(&w_s, 1920.0) {
                        return px;
                    }
                }
            }
            if let Some(w_attr) = el_get_attr(scope, iel, "width") {
                if let Some(px) = parse_px_len(&w_attr, 1920.0) {
                    return px;
                }
            }
            if let Some(iwin) = prop_obj(scope, iel, "_iframeWin") {
                if let Some(iw) = get_num(scope, iwin, "innerWidth").filter(|w| *w > 0.0) {
                    return iw;
                }
            }
        }
    }
    get_num(scope, global, "innerWidth")
        .filter(|w| *w > 0.0)
        .unwrap_or(1920.0)
}

/// Unified HTML §4.8.4.3.6–7 `<picture>` / `<source>` / `srcset` / `sizes` / `src`
/// source URL selector shared by parser boot, dynamic loads, and iframe resize.
pub(crate) fn pick_img_source_url_dom(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
) -> Option<String> {
    let vw = img_viewport_width(scope, global, img);
    let dpr = get_num(scope, global, "devicePixelRatio")
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(1.0);
    let is_iframe = img_owner_iframe_doc(scope, img).is_some();
    if let Some(parent) = prop_obj(scope, img, "parentNode") {
        let ptag = prop_to_str(scope, parent, "tagName")
            .unwrap_or_default()
            .to_ascii_lowercase();
        if ptag == "picture" {
            if let Some(ch) = prop_obj(scope, parent, "children") {
                let len = prop_u32(scope, ch, "length").unwrap_or(0);
                let match_media = (!is_iframe)
                    .then(|| prop_fn(scope, global, "matchMedia"))
                    .flatten();
                for i in 0..len {
                    let Some(c) = idx_obj(scope, ch, i) else {
                        continue;
                    };
                    if c.same_value(img.into()) {
                        break;
                    }
                    let ctag = prop_to_str(scope, c, "tagName")
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    if ctag != "source" {
                        continue;
                    }
                    if let Some(ty) = el_get_attr(scope, c, "type") {
                        if !is_supported_img_mime(&ty) {
                            continue;
                        }
                    }
                    if let Some(m) = el_get_attr(scope, c, "media").filter(|s| !s.trim().is_empty())
                    {
                        let matched = eval_simple_media_width(&m, vw).or_else(|| {
                            let mm = match_media?;
                            v8::tc_scope!(let tc, scope);
                            let mv = v8_str(tc, &m);
                            let res = mm
                                .call(tc, global.into(), &[mv.into()])
                                .and_then(as_obj)
                                .map(|o| prop_bool(tc, o, "matches"));
                            if tc.has_caught() {
                                tc.reset();
                                None
                            } else {
                                res
                            }
                        });
                        if matched == Some(false) {
                            continue;
                        }
                    }
                    let ss = el_get_attr(scope, c, "srcset");
                    let sz = el_get_attr(scope, c, "sizes");
                    if let Some(picked) =
                        select_srcset_candidate(ss.as_deref(), sz.as_deref(), None, vw, dpr)
                    {
                        return Some(picked);
                    }
                }
            }
        }
    }
    let ss = el_get_attr(scope, img, "srcset");
    let sz = el_get_attr(scope, img, "sizes");
    let src = el_get_attr(scope, img, "src");
    select_srcset_candidate(ss.as_deref(), sz.as_deref(), src.as_deref(), vw, dpr)
}

pub(crate) fn set_img_current_src(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    resolved_url: &str,
) {
    let st = priv_get(scope, img, PRIV_IMG_STATE)
        .and_then(as_obj)
        .or_else(|| {
            let undef = v8::undefined(scope);
            attach_img_state_impl(scope, global, img, undef.into(), undef.into())
        });
    if let Some(st) = st {
        set_prop_str(scope, st, "currentSrc", resolved_url);
    }
}

pub(crate) fn trigger_lazy_imgs_in_view(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    let maybe_boot = |sc: &mut v8::PinScope<'_, '_>, img: Local<'_, v8::Object>| {
        if prop_bool(sc, img, "_ditingRtBooted") {
            return;
        }
        let is_lazy =
            el_get_attr(sc, img, "loading").is_some_and(|v| v.trim().eq_ignore_ascii_case("lazy"));
        if !is_lazy {
            return;
        }
        if pick_img_source_url_dom(sc, global, img).is_none() {
            return;
        }
        set_prop_bool(sc, img, "_ditingRtBooted", true);
        trigger_img_load(sc, global, img);
    };
    if prop_to_str(scope, el, "tagName").is_some_and(|t| t.eq_ignore_ascii_case("IMG")) {
        maybe_boot(scope, el);
        return;
    }
    let sel = v8_str(scope, "img[loading]");
    if let Some(list) = call_method(scope, el, "querySelectorAll", &[sel.into()]).and_then(as_obj) {
        let len = prop_u32(scope, list, "length").unwrap_or(0).min(64);
        for i in 0..len {
            if let Some(img) = idx_obj(scope, list, i) {
                maybe_boot(scope, img);
            }
        }
    }
}

pub(crate) fn on_iframe_viewport_resized(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iframe_el: Local<'_, v8::Object>,
) {
    let Some(doc) = prop_obj(scope, iframe_el, "_iframeDoc") else {
        return;
    };
    let Some(root) = prop_obj(scope, doc, "_root") else {
        return;
    };
    let base = crate::webidl::iframe::iframe_scripts::iframe_doc_base_url(scope, global, doc);
    let sel = v8_str(scope, "picture img, img[srcset]");
    let Some(list) = call_method(scope, root, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        return;
    };
    let len = prop_u32(scope, list, "length").unwrap_or(0).min(64);
    for i in 0..len {
        let Some(img) = idx_obj(scope, list, i) else {
            continue;
        };
        let Some(raw) = pick_img_source_url_dom(scope, global, img) else {
            continue;
        };
        let resolved = url::Url::parse(raw.trim())
            .ok()
            .or_else(|| {
                url::Url::parse(&base)
                    .ok()
                    .and_then(|b| b.join(raw.trim()).ok())
            })
            .map(|u| u.to_string())
            .unwrap_or(raw);
        let prev = priv_get(scope, img, PRIV_IMG_STATE)
            .and_then(as_obj)
            .and_then(|st| prop_to_str(scope, st, "currentSrc"))
            .unwrap_or_default();
        if resolved != prev {
            trigger_img_load(scope, global, img);
        }
    }
}
