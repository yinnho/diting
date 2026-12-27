use async_trait::async_trait;

use super::{RawSearchResult, SearchEngine, SearchEngineError, SearchParams};

/// arXiv via the export.arxiv.org Atom API (free, no key). "academic"
/// category only — NOT general (#179): the API is full-text matching, so a
/// general query word-hits random papers (measured: "searxng" surfacing
/// quantum-memory abstracts). The other verticals (npm/pypi/github/…) match
/// name spaces and stay in general; arXiv's precision does not. SearXNG's
/// taxonomy agrees: arxiv is science-only, never general.
/// Connectivity: export.arxiv.org often times out from CN; fetch rides
/// [`super::get_direct_first`] (proxy-first when DITING_PROXY / :8800).
pub struct ArxivEngine;

impl ArxivEngine {
    pub fn new() -> Self {
        ArxivEngine
    }
}

#[async_trait]
impl SearchEngine for ArxivEngine {
    fn name(&self) -> &str {
        "arxiv"
    }

    fn categories(&self) -> &[&str] {
        &["academic"]
    }

    async fn search(
        &self,
        query: &str,
        params: SearchParams,
    ) -> Result<Vec<RawSearchResult>, SearchEngineError> {
        let start = params.pageno.saturating_sub(1).saturating_mul(10);
        // arXiv's Atom API requires explicit `+AND+` between multi-word terms
        // (`all:a+AND+all:b`); a bare `all:a%20b` matches poorly or returns empty.
        let search_expr = build_arxiv_search_expr(query);
        let url = format!(
            "https://export.arxiv.org/api/query?search_query={search_expr}&start={start}&max_results=10&sortBy=relevance",
        );

        const AX_HEADERS: &[(&str, &str)] = &[
            ("Accept", "application/atom+xml"),
            (
                "User-Agent",
                concat!(
                    "diting/",
                    env!("CARGO_PKG_VERSION"),
                    " (+https://github.com/yinnho/diting)"
                ),
            ),
        ];
        let body =
            super::get_api_direct_first_if(&url, AX_HEADERS, super::proxied_api_client, |b| {
                b.contains("<feed")
            })
            .await?;
        parse_arxiv_atom(&body)
    }
}

/// Build an arXiv `search_query` expression joining up to 6 significant query
/// tokens with `+AND+` so long paper titles resolve directly to the exact paper.
fn build_arxiv_search_expr(query: &str) -> String {
    let terms = super::query_plan::extract_query_terms(query);
    let clean: Vec<String> = terms
        .into_iter()
        .filter(|t| t.len() >= 2 && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .take(6)
        .collect();
    if clean.len() <= 1 {
        return format!("all:{}", super::encode_query_component(query.trim()));
    }
    clean
        .iter()
        .map(|t| format!("all:{}", super::encode_query_component(t)))
        .collect::<Vec<_>>()
        .join("+AND+")
}

/// Minimal Atom reader: entries are flat (no nesting beyond one level of
/// link/category), so a small hand-rolled extractor beats pulling in a
/// full XML crate dependency.
fn parse_arxiv_atom(body: &str) -> Result<Vec<RawSearchResult>, SearchEngineError> {
    let mut results = Vec::new();
    for entry in body.split("<entry>").skip(1) {
        let entry = match entry.split("</entry>").next() {
            Some(e) => e,
            None => continue,
        };

        let title = unescape_xml(tag_content(entry, "title"));
        // arXiv abstracts embed newlines; flatten for the snippet shape.
        let summary = unescape_xml(tag_content(entry, "summary"))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let raw_id_url = tag_content(entry, "id");
        if title.is_empty() || raw_id_url.is_empty() {
            continue;
        }
        let id_url = raw_id_url
            .strip_prefix("http://arxiv.org/")
            .map(|rest| format!("https://arxiv.org/{rest}"))
            .unwrap_or(raw_id_url);

        // Authors are repeated <name> elements.
        let authors: Vec<String> = entry
            .split("<author>")
            .skip(1)
            .map(|a| {
                unescape_xml(tag_content(
                    a.split("</author>").next().unwrap_or(""),
                    "name",
                ))
            })
            .filter(|n| !n.is_empty())
            .collect();

        // Categories are repeated <category term="..."/> attributes.
        let categories: Vec<&str> = split_categories(entry);
        let snippet = format!(
            "{} | [{}] | {} ({})",
            authors.join(", "),
            categories.join(", "),
            summary,
            tag_content(entry, "published"),
        );

        results.push(RawSearchResult {
            title,
            url: id_url,
            snippet,
            engine: "arxiv".into(),
            score: 0.0,
            cookies: Vec::new(),
            js_extract_result: None,
            image: None,
        });
    }
    // Score after collection so positions are stable regardless of skips.
    let total = results.len().max(1) as f64;
    for (i, r) in results.iter_mut().enumerate() {
        r.score = total - i as f64;
    }
    Ok(results)
}

fn tag_content(entry: &str, tag: &str) -> String {
    let open = format!("<{}>", tag);
    let close = format!("</{}>", tag);
    match entry.find(&open) {
        Some(start) => {
            let rest = &entry[start + open.len()..];
            match rest.find(&close) {
                Some(end) => rest[..end].trim().to_string(),
                None => String::new(),
            }
        }
        None => String::new(),
    }
}

fn split_categories(entry: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = entry;
    while let Some(pos) = rest.find("<category term=\"") {
        rest = &rest[pos + "<category term=\"".len()..];
        if let Some(end) = rest.find('"') {
            out.push(&rest[..end]);
            rest = &rest[end..];
        } else {
            break;
        }
    }
    out
}

fn unescape_xml(s: String) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::{parse_arxiv_atom, unescape_xml};

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <id>http://arxiv.org/abs/2401.00001v1</id>
    <updated>2024-01-01T00:00:00Z</updated>
    <published>2024-01-01T00:00:00Z</published>
    <title>A Study of &amp; Agents on the Web</title>
    <summary>Abstract with
      newlines   and spaces.</summary>
    <author><name>Ada Lovelace</name></author>
    <author><name>Alan Turing</name></author>
    <category term="cs.AI" />
    <category term="cs.CL" />
  </entry>
  <entry>
    <id></id>
    <title>missing id skipped</title>
  </entry>
</feed>"#;

    #[test]
    fn parses_entries_with_authors_and_categories() {
        let results = parse_arxiv_atom(SAMPLE).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title, "A Study of & Agents on the Web");
        assert_eq!(results[0].url, "https://arxiv.org/abs/2401.00001v1");
        assert!(
            results[0]
                .snippet
                .starts_with("Ada Lovelace, Alan Turing | [cs.AI, cs.CL] | ")
        );
        assert!(results[0].snippet.contains("(2024-01-01T00:00:00Z)"));
        // Newlines flattened.
        assert!(!results[0].snippet.contains('\n'));
        assert_eq!(results[0].score, 1.0);
        assert_eq!(results[0].engine, "arxiv");
    }

    #[test]
    fn unescape_handles_entity_order() {
        assert_eq!(unescape_xml("a &amp;lt; b".into()), "a &lt; b");
        assert_eq!(unescape_xml("&amp;".into()), "&");
    }
}
