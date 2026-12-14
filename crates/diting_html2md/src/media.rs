use crate::{Dom, NodeKind};

/// Private lazy-loading conventions, used only when standard sources are absent.
const LAZY_SOURCE_ATTRIBUTES: [&str; 3] = ["data-src", "data-lazy-src", "data-original"];

/// URL-bearing inputs consumed by Markdown conversion. Browser adapters use
/// this inventory to resolve the same inputs against the document base URL.
#[doc(hidden)]
pub fn resource_url_attributes(tag: &str) -> impl Iterator<Item = &'static str> {
    let (standard, lazy): (&[&str], bool) = match tag {
        "a" => (&["href"], false),
        "img" | "source" => (&["src", "srcset", "data-srcset"], true),
        "audio" | "iframe" => (&["src"], true),
        "video" => (&["src", "poster"], true),
        _ => (&[], false),
    };
    let lazy_count = if lazy {
        LAZY_SOURCE_ATTRIBUTES.len()
    } else {
        0
    };
    standard
        .iter()
        .copied()
        .chain(LAZY_SOURCE_ATTRIBUTES.into_iter().take(lazy_count))
}

/// Resolve the primary image resource, preferring responsive `<picture><source
/// srcset>` / `<img srcset>` over fallback `src` and lazy-loading attributes.
pub(crate) fn source<'a, D: Dom + ?Sized>(
    dom: &'a D,
    node: D::NodeId,
    picture_source: Option<&'a str>,
) -> Option<&'a str> {
    dom.attribute(node, "srcset")
        .and_then(largest_srcset_candidate)
        .or(picture_source)
        .or_else(|| direct_attribute(dom, node, "src", true))
        .or_else(|| {
            dom.attribute(node, "data-srcset")
                .and_then(largest_srcset_candidate)
        })
        .or_else(|| {
            LAZY_SOURCE_ATTRIBUTES
                .into_iter()
                .find_map(|name| direct_attribute(dom, node, name, true))
        })
}

/// Inspect direct `<source>` children of a `<picture>` element in document
/// order per HTML5 §4.8.4.2 and return the highest-resolution candidate from
/// the first matching `<source>` with a valid image `srcset`.
pub(crate) fn picture_source<D: Dom + ?Sized>(
    dom: &D,
    picture: D::NodeId,
    depth: usize,
    limit: usize,
) -> Option<&str> {
    if depth + 1 >= limit {
        return None;
    }
    for child in dom.children(picture) {
        if dom.node_kind(child) != NodeKind::Element("source") {
            continue;
        }
        if let Some(mime) = dom.attribute(child, "type").map(str::trim) {
            if !mime.is_empty() && !mime.to_ascii_lowercase().starts_with("image/") {
                continue;
            }
        }
        if let Some(media) = dom.attribute(child, "media").map(str::trim) {
            if !media.is_empty() && !source_media_matches_desktop(media) {
                continue;
            }
        }
        if let Some(best) = dom
            .attribute(child, "srcset")
            .and_then(largest_srcset_candidate)
            .or_else(|| {
                dom.attribute(child, "data-srcset")
                    .and_then(largest_srcset_candidate)
            })
        {
            return Some(best);
        }
    }
    None
}

/// Evaluate a `<picture><source media="...">` query against the standard
/// desktop viewport (1280×720, light color scheme, fine hover pointer) per
/// HTML5 §4.8.4.2 so mobile/tablet/print/dark-mode `<source>` candidates do not
/// override desktop `<img>` sources.
fn source_media_matches_desktop(media: &str) -> bool {
    const DESKTOP_W: f64 = 1280.0;
    const DESKTOP_H: f64 = 720.0;

    media.split(',').any(|raw| {
        let mut q = raw.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        let negated = if let Some(rest) = q.strip_prefix("not ") {
            q = rest.trim().to_string();
            true
        } else {
            if let Some(rest) = q.strip_prefix("only ") {
                q = rest.trim().to_string();
            }
            false
        };
        let mut matched = true;
        for part in split_media_and(&q) {
            let token = part.trim();
            if token.is_empty() {
                continue;
            }
            let ok = if token.starts_with('(') && token.ends_with(')') {
                eval_media_feature(&token[1..token.len() - 1], DESKTOP_W, DESKTOP_H)
            } else {
                match token {
                    "all" | "screen" => true,
                    "print" | "speech" => false,
                    _ => true,
                }
            };
            if !ok {
                matched = false;
                break;
            }
        }
        if negated {
            !matched
        } else {
            matched
        }
    })
}

fn split_media_and(q: &str) -> Vec<&str> {
    let bytes = q.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ if depth == 0 && bytes[i..].starts_with(b"and") => {
                let before_ok =
                    i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b')';
                let after = i + 3;
                let after_ok = after >= bytes.len()
                    || bytes[after].is_ascii_whitespace()
                    || bytes[after] == b'(';
                if before_ok && after_ok {
                    parts.push(&q[start..i]);
                    start = after;
                    i = after;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&q[start..]);
    parts
}

fn parse_media_px(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if let Some(n) = s.strip_suffix("px") {
        return n.trim().parse::<f64>().ok().filter(|v| v.is_finite());
    }
    if let Some(n) = s.strip_suffix("rem").or_else(|| s.strip_suffix("em")) {
        return n
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| v * 16.0);
    }
    if s == "0" {
        return Some(0.0);
    }
    None
}

fn eval_media_feature(expr: &str, vw: f64, vh: f64) -> bool {
    let expr = expr.trim();
    if let Some((name, val)) = expr.split_once(':') {
        let name = name.trim();
        let val = val.trim();
        return match name {
            "max-width" | "max-device-width" => parse_media_px(val).is_none_or(|px| vw <= px),
            "min-width" | "min-device-width" => parse_media_px(val).is_none_or(|px| vw >= px),
            "width" => parse_media_px(val).is_none_or(|px| (vw - px).abs() < 0.5),
            "max-height" | "max-device-height" => parse_media_px(val).is_none_or(|px| vh <= px),
            "min-height" | "min-device-height" => parse_media_px(val).is_none_or(|px| vh >= px),
            "height" => parse_media_px(val).is_none_or(|px| (vh - px).abs() < 0.5),
            "orientation" => val != "portrait",
            "prefers-color-scheme" => val != "dark",
            "pointer" => val != "coarse",
            "hover" => val != "none",
            _ => true,
        };
    }
    // Media Queries Level 4 range syntax: e.g. `width <= 759px`, `760px <= width < 1024px`.
    let eval_cmp = |lhs: &str, op: &str, rhs: &str| -> Option<bool> {
        let axis = |s: &str| match s.trim() {
            "width" => Some(vw),
            "height" => Some(vh),
            _ => None,
        };
        let (a, b) = if let (Some(av), Some(bv)) = (axis(lhs), parse_media_px(rhs)) {
            (av, bv)
        } else if let (Some(av), Some(bv)) = (parse_media_px(lhs), axis(rhs)) {
            (av, bv)
        } else {
            return None;
        };
        Some(match op {
            "<=" => a <= b,
            "<" => a < b,
            ">=" => a >= b,
            ">" => a > b,
            "=" => (a - b).abs() < 0.5,
            _ => true,
        })
    };
    fn find_first_cmp(s: &str) -> Option<(usize, &'static str)> {
        let bytes = s.as_bytes();
        for i in 0..bytes.len() {
            match bytes[i] {
                b'<' => {
                    return Some(if bytes.get(i + 1) == Some(&b'=') {
                        (i, "<=")
                    } else {
                        (i, "<")
                    });
                }
                b'>' => {
                    return Some(if bytes.get(i + 1) == Some(&b'=') {
                        (i, ">=")
                    } else {
                        (i, ">")
                    });
                }
                b'=' => return Some((i, "=")),
                _ => {}
            }
        }
        None
    }
    if let Some((pos1, op1)) = find_first_cmp(expr) {
        let lhs = &expr[..pos1];
        let rhs = &expr[pos1 + op1.len()..];
        if let Some((pos2, op2)) = find_first_cmp(rhs) {
            let mid = &rhs[..pos2];
            let end = &rhs[pos2 + op2.len()..];
            let r1 = eval_cmp(lhs, op1, mid).unwrap_or(true);
            let r2 = eval_cmp(mid, op2, end).unwrap_or(true);
            return r1 && r2;
        }
        return eval_cmp(lhs, op1, rhs).unwrap_or(true);
    }
    true
}

fn direct_source<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> Option<&str> {
    direct_attribute(dom, node, "src", false).or_else(|| {
        LAZY_SOURCE_ATTRIBUTES
            .into_iter()
            .find_map(|name| direct_attribute(dom, node, name, false))
    })
}

pub(crate) fn direct_attribute<'a, D: Dom + ?Sized>(
    dom: &'a D,
    node: D::NodeId,
    name: &str,
    image: bool,
) -> Option<&'a str> {
    dom.attribute(node, name).map(str::trim).filter(|value| {
        !value.is_empty()
            && !value.starts_with('#')
            && *value != "about:blank"
            && safe_url(value, image)
    })
}

/// A validated HTML responsive-image candidate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SrcsetCandidate<'a> {
    pub url: &'a str,
    pub descriptor: &'a str,
    pub width: Option<u64>,
    pub height: Option<u64>,
    pub density: Option<f64>,
}

/// Parse HTML `srcset` syntax, discarding malformed candidates.
pub fn parse_srcset(srcset: &str) -> Vec<SrcsetCandidate<'_>> {
    let bytes = srcset.as_bytes();
    let mut offset = 0;
    let mut candidates = Vec::new();
    while offset < bytes.len() {
        while offset < bytes.len() && (bytes[offset].is_ascii_whitespace() || bytes[offset] == b',')
        {
            offset += 1;
        }
        let url_start = offset;
        while offset < bytes.len() && !bytes[offset].is_ascii_whitespace() {
            offset += 1;
        }
        if url_start == offset {
            break;
        }
        let mut url_end = offset;
        while url_end > url_start && bytes[url_end - 1] == b',' {
            url_end -= 1;
        }
        let url = &srcset[url_start..url_end];
        if url_end < offset {
            if !url.is_empty() {
                candidates.push(SrcsetCandidate {
                    url,
                    descriptor: "",
                    width: None,
                    height: None,
                    density: None,
                });
            }
            continue;
        }

        let descriptor_start = offset;
        let mut in_parentheses = false;
        while offset < bytes.len() {
            match bytes[offset] {
                b'(' => in_parentheses = true,
                b')' => in_parentheses = false,
                b',' if !in_parentheses => break,
                _ => {}
            }
            offset += 1;
        }
        let descriptor = srcset[descriptor_start..offset].trim_ascii();
        if let Some((width, height, density)) = descriptor_values(descriptor) {
            if !url.is_empty() {
                candidates.push(SrcsetCandidate {
                    url,
                    descriptor,
                    width,
                    height,
                    density,
                });
            }
        }
    }
    candidates
}

fn descriptor_values(descriptor: &str) -> Option<(Option<u64>, Option<u64>, Option<f64>)> {
    if descriptor.is_empty() {
        return Some((None, None, None));
    }
    let mut width = None;
    let mut height = None;
    let mut density = None;
    for token in descriptor.split_ascii_whitespace() {
        if let Some(value) = token.strip_suffix('w') {
            if width.is_some() {
                return None;
            }
            width = Some(valid_positive_integer(value)?);
        } else if let Some(value) = token.strip_suffix('h') {
            if height.is_some() {
                return None;
            }
            height = Some(valid_positive_integer(value)?);
        } else {
            let value = token.strip_suffix('x')?;
            if density.is_some() {
                return None;
            }
            density = Some(valid_positive_float(value)?);
        }
    }
    match (width, height, density) {
        (Some(_), _, None) | (None, None, Some(_)) => Some((width, height, density)),
        _ => None,
    }
}

fn valid_positive_integer(value: &str) -> Option<u64> {
    (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| value.parse::<u64>().ok())
        .flatten()
        .filter(|value| *value > 0)
}

fn valid_positive_float(value: &str) -> Option<f64> {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes[0] == b'+' {
        return None;
    }
    let mut offset = usize::from(bytes[0] == b'-');
    if offset == bytes.len() {
        return None;
    }
    let integer_start = offset;
    while offset < bytes.len() && bytes[offset].is_ascii_digit() {
        offset += 1;
    }
    let has_integer = offset > integer_start;
    let mut has_fraction = false;
    if bytes.get(offset) == Some(&b'.') {
        offset += 1;
        let fraction = offset;
        while offset < bytes.len() && bytes[offset].is_ascii_digit() {
            offset += 1;
        }
        if fraction == offset {
            return None;
        }
        has_fraction = true;
    }
    if !has_integer && !has_fraction {
        return None;
    }
    if matches!(bytes.get(offset), Some(b'e' | b'E')) {
        offset += 1;
        if matches!(bytes.get(offset), Some(b'+' | b'-')) {
            offset += 1;
        }
        let exponent = offset;
        while offset < bytes.len() && bytes[offset].is_ascii_digit() {
            offset += 1;
        }
        if exponent == offset {
            return None;
        }
    }
    (offset == bytes.len())
        .then(|| value.parse::<f64>().ok())
        .flatten()
        .filter(|value| value.is_finite() && *value >= 0.0)
}

fn largest_srcset_candidate(srcset: &str) -> Option<&str> {
    parse_srcset(srcset)
        .into_iter()
        .filter(|candidate| safe_url(candidate.url, true))
        .max_by(|left, right| {
            let score = |candidate: &SrcsetCandidate<'_>| {
                candidate
                    .width
                    .map(|v| v as f64)
                    .or(candidate.density)
                    .unwrap_or(1.0)
            };
            score(left).total_cmp(&score(right))
        })
        .map(|candidate| candidate.url)
}

pub(crate) fn safe_url(value: &str, image: bool) -> bool {
    let normalized: String = value
        .trim()
        .chars()
        .filter(|ch| !ch.is_ascii_control())
        .collect();
    let Some((scheme, _)) = normalized.split_once(':') else {
        return true;
    };
    if scheme.contains(['/', '#', '?']) {
        return true;
    }
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "mailto" | "tel" | "ftp" | "file"
    ) || (image && normalized.to_ascii_lowercase().starts_with("data:image/"))
}

pub(crate) fn sources<'a, D: Dom + ?Sized>(
    dom: &'a D,
    node: D::NodeId,
    tag: &str,
    depth: usize,
    limit: usize,
) -> Vec<&'a str> {
    let mut urls = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Some(src) = direct_source(dom, node) {
        seen.insert(src);
        urls.push(src);
    }
    if tag != "iframe" && depth + 1 < limit {
        for id in dom.children(node) {
            if dom.node_kind(id) == NodeKind::Element("source") {
                if let Some(src) = direct_source(dom, id) {
                    if seen.insert(src) {
                        urls.push(src);
                    }
                }
            }
        }
    }
    urls
}

pub(crate) fn label<'a, D: Dom + ?Sized>(dom: &'a D, node: D::NodeId, tag: &str) -> &'a str {
    dom.attribute(node, "aria-label")
        .filter(|label| !label.trim().is_empty())
        .or_else(|| {
            dom.attribute(node, "title")
                .filter(|label| !label.trim().is_empty())
        })
        .unwrap_or(match tag {
            "video" => "Video",
            "audio" => "Audio",
            _ => "Embedded content",
        })
}

pub(crate) fn link_href<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> Option<&str> {
    dom.attribute(node, "href")
        .filter(|href| !href.is_empty() && safe_link_url(href))
}

pub(crate) fn safe_link_url(value: &str) -> bool {
    let normalized: String = value
        .trim()
        .chars()
        .filter(|c| !c.is_ascii_control())
        .collect();
    let normalized = normalized.to_ascii_lowercase();
    if normalized.starts_with("javascript:") || normalized.starts_with("vbscript:") {
        return false;
    }
    if let Some(after_data) = normalized.strip_prefix("data:") {
        let media = after_data.split([';', ',']).next().unwrap_or("").trim();
        if matches!(
            media,
            "text/html"
                | "application/xhtml+xml"
                | "image/svg+xml"
                | "text/javascript"
                | "application/javascript"
                | "text/xml"
                | "application/xml"
        ) {
            return false;
        }
    }
    true
}

pub(crate) fn poster_label<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> String {
    format!("{} poster", label(dom, node, "video"))
}

pub(crate) fn poster<'a, D: Dom + ?Sized>(
    dom: &'a D,
    node: D::NodeId,
    tag: &str,
) -> Option<&'a str> {
    (tag == "video")
        .then(|| direct_attribute(dom, node, "poster", true))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::source_media_matches_desktop;

    #[test]
    fn round42_media_query_multibyte_utf8_and_double_bound_ranges() {
        // Multibyte UTF-8 characters inside `media` previously panicked in
        // `q[i..].starts_with("and")` when `i` stepped into a continuation byte.
        assert!(source_media_matches_desktop(
            "(min-width: 10px) /* 中文 */ and (max-width: 2000px)"
        ));
        assert!(!source_media_matches_desktop(
            "screen /* 日本語 */ and (max-width: 600px)"
        ));
        // Double-bound MQ Level 4 range `760px < width <= 1024px`: desktop is 1280px,
        // so it must NOT match (previously `<=` matched before `<` and returned true).
        assert!(!source_media_matches_desktop("(760px < width <= 1024px)"));
        assert!(source_media_matches_desktop("(760px < width <= 1440px)"));
    }

    #[test]
    fn round59_safe_link_url_blocks_active_data_media_types() {
        use super::safe_link_url;
        for bad in [
            "javascript:alert(1)",
            "vbscript:msgbox(1)",
            "data:text/html,<script>alert(1)</script>",
            "data: text/html;base64,PHNjcmlwdD4=",
            "data:image/svg+xml,<svg onload=alert(1)>",
            "DATA:IMAGE/SVG+XML;base64,PHN2Zz4=",
            "data:text/javascript,alert(1)",
            "data:application/javascript,alert(1)",
            "data:text/xml,<x/>",
            "data:application/xml,<x/>",
        ] {
            assert!(!safe_link_url(bad), "expected blocked: {bad}");
        }
        for ok in [
            "https://example.test/page",
            "/relative/path",
            "mailto:user@example.test",
            "data:text/plain,hello",
        ] {
            assert!(safe_link_url(ok), "expected allowed: {ok}");
        }
    }
}
