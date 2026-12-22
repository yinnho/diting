pub use diting_html5ever;
pub mod data_url;
pub mod export;
pub mod selector;
mod selector_lang;
pub mod serialize;
pub mod tree;
pub mod tree_sink;
pub mod xml_parse;

pub use export::{
    DomExportOptions, EmbeddedDoc, EmbeddedDocProvider, ExportResult, FrameInlineMode,
};
pub use tree::{
    is_valid_custom_element_name, is_valid_shadow_host_local_name, AttachShadowError, DomReadView,
    DomTree, NodeData, NodeId, ShadowRootFlags, ShadowRootMode,
};
pub use tree_sink::{
    parse_fragment, parse_fragment_with_context, parse_fragment_with_options,
    parse_fragment_without_dsd, parse_fragment_without_dsd_with_context, parse_html,
    parse_html_with_options, parse_template_fragment, parse_template_fragment_without_dsd,
};
pub use xml_parse::{
    collect_in_scope_xml_ns, parse_xml, parse_xml_fragment_strict, parse_xml_strict,
    parse_xml_with_error_doc, XmlParseError, XML_PARSERERROR_NS,
};

#[cfg(test)]
mod tests;

/// RFC 6761 / W3C Secure Contexts loopback host check (`localhost`,
/// `*.localhost`, IPv4 `127.0.0.0/8`, IPv6 `::1`, and IPv4-mapped
/// `::ffff:127.0.0.0/8`), accepting optional bracketed IPv6 literals and
/// trailing DNS root dots.
pub fn is_loopback_host(host: &str) -> bool {
    let h = host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host.trim());
    let h_nodot = h.trim_end_matches('.');
    if h_nodot.eq_ignore_ascii_case("localhost")
        || h_nodot.rsplit_once('.').is_some_and(|(left, right)| {
            !left.is_empty() && right.eq_ignore_ascii_case("localhost")
        })
    {
        return true;
    }
    match h.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(std::net::IpAddr::V6(v6)) => {
            v6.is_loopback() || matches!(v6.to_ipv4_mapped(), Some(v4) if v4.is_loopback())
        }
        Err(_) => false,
    }
}

/// Split `value` on top-level commas outside `(...)`, `[...]`, quoted strings
/// (`"..."` / `'...'`), and `\`-escaped characters, preserving raw untrimmed
/// slices (including empty segments).
pub fn split_top_level_commas_raw(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut quote: Option<char> = None;
    let mut start = 0usize;
    let mut chars = value.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            let _ = chars.next();
            continue;
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '[' => bracket += 1,
            ']' => bracket = bracket.saturating_sub(1),
            ',' if paren == 0 && bracket == 0 => {
                parts.push(&value[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&value[start..]);
    parts
}

/// Split on commas outside any parenthesis, bracket, or quoted string —
/// `rgb(1, 2, 3)` stays one piece, `counters(x, ", ")` keeps its separator
/// whole. Trims each piece and drops empty entries.
pub fn split_top_level_commas(value: &str) -> Vec<String> {
    split_top_level_commas_raw(value)
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}
