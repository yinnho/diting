//! Search query planning: `site:<domain>` extraction, domain-aware vertical
//! routing, post-merge domain filtering, and query-term relevance scoring.

use url::Url;

use super::RawSearchResult;

/// Parsed search query plan derived once per `/search` invocation.
#[derive(Debug, Clone)]
pub(crate) struct QueryPlan {
    /// Original query verbatim.
    pub(crate) raw_query: String,
    /// Query shaped for web-scale SERP engines (`(site:a.com)` simplified to `site:a.com`).
    pub(crate) web_query: String,
    /// Query with all `site:<domain>` clauses and orphaned boolean wrappers removed.
    pub(crate) clean_query: String,
    /// Explicit host filters extracted from `site:<domain>` tokens (lowercased).
    pub(crate) site_domains: Vec<String>,
    /// Significant lowercase terms extracted from `clean_query` for relevance scoring.
    pub(crate) query_terms: Vec<String>,
}

const EN_STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "can", "do", "does", "for", "from", "has",
    "have", "how", "in", "into", "is", "it", "not", "of", "on", "or", "out", "that", "the",
    "their", "this", "to", "was", "what", "when", "where", "which", "who", "why", "will", "with",
    "you", "your",
];

/// Engines that natively understand `site:<domain>` across the open web.
fn is_web_serp_engine(name: &str) -> bool {
    matches!(
        name,
        "baidu" | "bing" | "duckduckgo" | "sogou" | "bing_news"
    )
}

/// Vertical/API engines whose native index covers a specific site/domain,
/// and which do not understand `site:<domain>` syntax literally.
fn is_vertical_api_engine(name: &str) -> bool {
    matches!(
        name,
        "arxiv"
            | "openalex"
            | "github"
            | "sogou_wechat"
            | "mdn"
            | "wikipedia"
            | "stackexchange"
            | "hn"
            | "pypi"
            | "npm"
            | "huggingface"
            | "rubygems"
    )
}

/// Vertical engines whose index directly serves `domain`.
fn vertical_engines_for_domain(domain: &str) -> &'static [&'static str] {
    let d = domain.strip_prefix("www.").unwrap_or(domain);
    if d == "arxiv.org" || d.ends_with(".arxiv.org") {
        &["arxiv", "openalex"]
    } else if d == "github.com" || d.ends_with(".github.com") {
        &["github"]
    } else if d == "mp.weixin.qq.com" || d == "weixin.qq.com" || d.ends_with(".weixin.qq.com") {
        &["sogou_wechat"]
    } else if d == "developer.mozilla.org" {
        &["mdn"]
    } else if d == "wikipedia.org" || d.ends_with(".wikipedia.org") {
        &["wikipedia"]
    } else if d == "stackoverflow.com"
        || d.ends_with(".stackoverflow.com")
        || d == "stackexchange.com"
        || d.ends_with(".stackexchange.com")
    {
        &["stackexchange"]
    } else if d == "news.ycombinator.com" {
        &["hn"]
    } else if d == "pypi.org" {
        &["pypi"]
    } else if d == "npmjs.com" || d.ends_with(".npmjs.com") {
        &["npm"]
    } else if d == "huggingface.co" || d.ends_with(".huggingface.co") {
        &["huggingface"]
    } else if d == "rubygems.org" {
        &["rubygems"]
    } else {
        &[]
    }
}

fn clean_site_domain(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim_matches(|c: char| matches!(c, '(' | ')' | '"' | '\'' | ',' | ';' | '/'))
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let host = trimmed
        .split('/')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if host.is_empty() || !host.contains('.') || host.contains(char::is_whitespace) {
        return None;
    }
    Some(host)
}

fn is_cjk_ideograph(c: char) -> bool {
    matches!(
        c,
        '\u{4E00}'..='\u{9FFF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{AC00}'..='\u{D7AF}'
    )
}

/// Extract normalized significant query terms (ASCII words + CJK runs/bigrams)
/// preserving first-appearance order and deduplicating.
pub(crate) fn extract_query_terms(text: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut ascii_buf = String::new();
    let mut cjk_buf: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut Vec<String>| {
        if buf.len() >= 2 {
            let low = buf.to_ascii_lowercase();
            if !EN_STOPWORDS.contains(&low.as_str()) && !out.contains(&low) {
                out.push(low);
            }
        }
        buf.clear();
    };
    let flush_cjk = |buf: &mut Vec<char>, out: &mut Vec<String>| {
        if buf.len() == 1 {
            let s: String = buf.iter().collect();
            if !out.contains(&s) {
                out.push(s);
            }
        } else if buf.len() >= 2 {
            // Emit non-overlapping 2-char shingles (plus the tail pair) so
            // multi-character Chinese phrases match reliably without requiring
            // a heavy word segmenter.
            let mut i = 0;
            while i + 1 < buf.len() {
                let pair: String = buf[i..i + 2].iter().collect();
                if !out.contains(&pair) {
                    out.push(pair);
                }
                i += 2;
            }
            if buf.len() % 2 == 1 {
                let tail: String = buf[buf.len() - 2..].iter().collect();
                if !out.contains(&tail) {
                    out.push(tail);
                }
            }
        }
        buf.clear();
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            flush_cjk(&mut cjk_buf, &mut terms);
            ascii_buf.push(ch);
        } else if is_cjk_ideograph(ch) {
            flush_ascii(&mut ascii_buf, &mut terms);
            cjk_buf.push(ch);
        } else {
            flush_ascii(&mut ascii_buf, &mut terms);
            flush_cjk(&mut cjk_buf, &mut terms);
        }
    }
    flush_ascii(&mut ascii_buf, &mut terms);
    flush_cjk(&mut cjk_buf, &mut terms);

    // Fallback: if stopword filtering stripped everything, keep raw words.
    if terms.is_empty() {
        for tok in text.split_whitespace() {
            let cleaned = tok
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase();
            if !cleaned.is_empty() && !terms.contains(&cleaned) {
                terms.push(cleaned);
            }
        }
    }
    terms
}

impl QueryPlan {
    pub(crate) fn parse(query: &str) -> Self {
        let mut site_domains: Vec<String> = Vec::new();
        let mut kept_tokens: Vec<&str> = Vec::new();
        let mut prev_was_site = false;

        for tok in query.split_whitespace() {
            let core = tok.trim_matches(|c: char| matches!(c, '(' | ')'));
            if let Some(rest) = core
                .strip_prefix("site:")
                .or_else(|| core.strip_prefix("SITE:"))
                .or_else(|| core.strip_prefix("Site:"))
            {
                if let Some(dom) = clean_site_domain(rest) {
                    if !site_domains.contains(&dom) {
                        site_domains.push(dom);
                    }
                    prev_was_site = true;
                    continue;
                }
            }
            // Drop boolean `OR` connectors or lone parens between `site:` clauses.
            if prev_was_site && (tok.eq_ignore_ascii_case("OR") || tok == "(" || tok == ")") {
                continue;
            }
            prev_was_site = false;
            kept_tokens.push(tok);
        }

        // Trim any stray leading/trailing `OR` left behind when `site:` was at the end.
        while kept_tokens
            .last()
            .is_some_and(|t| t.eq_ignore_ascii_case("OR") || *t == "(" || *t == ")")
        {
            kept_tokens.pop();
        }
        while kept_tokens
            .first()
            .is_some_and(|t| t.eq_ignore_ascii_case("OR") || *t == "(" || *t == ")")
        {
            kept_tokens.remove(0);
        }

        let clean_query = kept_tokens.join(" ");
        let web_query = if site_domains.len() == 1 {
            if clean_query.is_empty() {
                format!("site:{}", site_domains[0])
            } else {
                format!("{clean_query} site:{}", site_domains[0])
            }
        } else {
            query.to_string()
        };
        let query_terms = extract_query_terms(if clean_query.is_empty() {
            query
        } else {
            &clean_query
        });

        QueryPlan {
            raw_query: query.to_string(),
            web_query,
            clean_query,
            site_domains,
            query_terms,
        }
    }

    /// Decide whether `engine_name` should run for this query and what query
    /// string it should receive.
    pub(crate) fn engine_query_and_allowed(
        &self,
        engine_name: &str,
        in_requested_categories: bool,
        has_explicit_filter: bool,
    ) -> Option<String> {
        if has_explicit_filter {
            if !in_requested_categories {
                return None;
            }
            if !self.site_domains.is_empty() && is_vertical_api_engine(engine_name) {
                let q = if self.clean_query.is_empty() {
                    self.raw_query.clone()
                } else {
                    self.clean_query.clone()
                };
                return Some(q);
            }
            return Some(if is_web_serp_engine(engine_name) {
                self.web_query.clone()
            } else {
                self.raw_query.clone()
            });
        }

        if self.site_domains.is_empty() {
            return in_requested_categories.then(|| self.raw_query.clone());
        }

        // With explicit `site:<domain>` constraints:
        // 1. Web SERP engines stay eligible (if in requested categories) and get `web_query`.
        if is_web_serp_engine(engine_name) {
            return in_requested_categories.then(|| self.web_query.clone());
        }

        // 2. Domain-matching vertical engines are promoted automatically with `clean_query`
        //    (e.g. `site:arxiv.org` activates `arxiv`/`openalex`; `site:mp.weixin.qq.com`
        //    feeds clean query to `sogou_wechat`), while unrelated verticals are suppressed.
        let matches_vertical = self
            .site_domains
            .iter()
            .any(|d| vertical_engines_for_domain(d).contains(&engine_name));
        if matches_vertical {
            let q = if self.clean_query.is_empty() {
                self.raw_query.clone()
            } else {
                self.clean_query.clone()
            };
            return Some(q);
        }

        // Non-vertical custom/private engines (e.g. meilisearch) respect category membership.
        if !is_vertical_api_engine(engine_name) && in_requested_categories {
            return Some(self.raw_query.clone());
        }
        None
    }

    /// True if `url` satisfies the query's `site:<domain>` filter (or if none was given).
    pub(crate) fn url_matches_site(&self, url: &str) -> bool {
        if self.site_domains.is_empty() {
            return true;
        }
        let Ok(parsed) = Url::parse(url) else {
            return false;
        };
        let Some(raw_host) = parsed.host_str() else {
            return false;
        };
        let host = raw_host.to_ascii_lowercase();
        let host_no_www = host.strip_prefix("www.").unwrap_or(&host);
        self.site_domains.iter().any(|d| {
            let target = d.strip_prefix("www.").unwrap_or(d);
            host == *d
                || host_no_www == target
                || host.ends_with(&format!(".{d}"))
                || host_no_www.ends_with(&format!(".{target}"))
        })
    }

    /// Relevance score multiplier in `(0.0, 1.4]` based on query-term coverage
    /// in `title + url + snippet`. Demotes anti-bot 1-word decoy hits well below
    /// results that actually answer the multi-term query.
    pub(crate) fn relevance_multiplier(&self, title: &str, url: &str, snippet: &str) -> f64 {
        let total = self.query_terms.len();
        if total < 2 {
            return 1.0;
        }
        let hay = format!("{title} {url} {snippet}").to_lowercase();
        let matched = self
            .query_terms
            .iter()
            .filter(|t| hay.contains(t.as_str()))
            .count();
        if matched == 0 {
            return 0.08;
        }
        if total >= 3 && matched == 1 {
            return 0.22;
        }
        let ratio = matched as f64 / total as f64;
        0.45 + 0.95 * ratio
    }

    /// Unauthenticated GitHub repository search has a hard 10 req/min IP limit.
    /// For default `categories=general` queries without `GITHUB_TOKEN`/`GH_TOKEN`,
    /// reserve that quota for queries that look like a repository slug or
    /// explicitly ask for GitHub/code repositories.
    pub(crate) fn github_should_run_unauthenticated(&self) -> bool {
        let q = self.clean_query.trim();
        if q.is_empty() {
            return false;
        }
        let low = q.to_ascii_lowercase();
        if low.contains("github")
            || low.contains("repo")
            || low.contains("开源")
            || low.contains("仓库")
        {
            return true;
        }
        let tokens: Vec<&str> = q.split_whitespace().collect();
        if tokens.len() <= 3
            && tokens.iter().any(|t| {
                let valid_slug = |s: &str| {
                    !s.is_empty()
                        && s.chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                };
                if let Some((a, b)) = t.split_once('/') {
                    valid_slug(a) && valid_slug(b)
                } else {
                    false
                }
            })
        {
            return true;
        }
        tokens.len() <= 2
            && tokens.iter().any(|t| {
                t.contains('-')
                    && t.len() >= 5
                    && t.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                    && t.chars().any(|c| c.is_ascii_alphabetic())
            })
    }
}

/// Detect Bing's anti-scraper "first-word-only" soft-block where a multi-word
/// (or `site:`-constrained) query returns HTTP 200 with 10 generic results for
/// ONLY the first word (e.g. `"BRIGHT A Realistic Benchmark"` -> `"Bright Money"`).
pub(crate) fn looks_like_first_word_decoy(query: &str, results: &[RawSearchResult]) -> bool {
    if results.len() < 3 {
        return false;
    }
    let plan = QueryPlan::parse(query);
    let sample = &results[..results.len().min(5)];

    // Signal A: explicit `site:<domain>` query where NONE of the top-5 results
    // come from any requested domain.
    if !plan.site_domains.is_empty() && sample.iter().all(|r| !plan.url_matches_site(&r.url)) {
        return true;
    }

    // Signal B: multi-term query (>= 3 distinct significant terms) where NONE of
    // the top-5 results contain ANY term after the very first query term.
    if plan.query_terms.len() >= 3 {
        let rest = &plan.query_terms[1..];
        let any_rest_hit = sample.iter().any(|r| {
            let hay = format!("{} {} {}", r.title, r.url, r.snippet).to_lowercase();
            rest.iter().any(|t| hay.contains(t.as_str()))
        });
        if !any_rest_hit {
            return true;
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(title: &str, url: &str, snippet: &str) -> RawSearchResult {
        RawSearchResult {
            title: title.into(),
            url: url.into(),
            snippet: snippet.into(),
            engine: "bing".into(),
            score: 1.0,
            cookies: vec![],
            js_extract_result: None,
            image: None,
        }
    }

    #[test]
    fn parse_site_operator_and_parenthesized_vertical() {
        let p = QueryPlan::parse("DeepSeek site:mp.weixin.qq.com");
        assert_eq!(p.site_domains, vec!["mp.weixin.qq.com"]);
        assert_eq!(p.clean_query, "DeepSeek");
        assert_eq!(p.web_query, "DeepSeek site:mp.weixin.qq.com");
        assert!(p.url_matches_site("https://mp.weixin.qq.com/s?__biz=abc"));
        assert!(!p.url_matches_site("https://stackoverflow.com/questions/1"));

        let p2 = QueryPlan::parse("BRIGHT Benchmark (site:arxiv.org)");
        assert_eq!(p2.site_domains, vec!["arxiv.org"]);
        assert_eq!(p2.clean_query, "BRIGHT Benchmark");
        assert_eq!(p2.web_query, "BRIGHT Benchmark site:arxiv.org");
        assert_eq!(
            p2.engine_query_and_allowed("arxiv", false, false)
                .as_deref(),
            Some("BRIGHT Benchmark")
        );
        assert_eq!(
            p2.engine_query_and_allowed("stackexchange", true, false),
            None
        );
    }

    #[test]
    fn parse_multi_site_or_clause() {
        let p = QueryPlan::parse("rust async (site:github.com OR site:docs.rs)");
        assert_eq!(p.site_domains, vec!["github.com", "docs.rs"]);
        assert_eq!(p.clean_query, "rust async");
        assert!(p.url_matches_site("https://github.com/tokio-rs/tokio"));
        assert!(p.url_matches_site("https://docs.rs/tokio/latest"));
        assert!(!p.url_matches_site("https://example.com"));
    }

    #[test]
    fn detects_bing_first_word_soft_block() {
        let decoys = vec![
            raw(
                "Bright Money - AI Loan",
                "https://www.brightmoney.co/",
                "Cash advance app",
            ),
            raw(
                "Bright Event Rentals",
                "https://bright.com/",
                "Special event rental",
            ),
            raw(
                "Bright MLS",
                "https://www.brightmls.com/",
                "Real estate MLS",
            ),
        ];
        assert!(looks_like_first_word_decoy(
            "BRIGHT A Realistic and Challenging Benchmark for Retrieval",
            &decoys
        ));
        assert!(looks_like_first_word_decoy(
            "DeepSeek search API site:reddit.com",
            &[
                raw("DeepSeek", "https://www.deepseek.com/", "Into the Unknown"),
                raw("DeepSeek App", "https://download.deepseek.com/", "App"),
                raw("DeepSeek GitHub", "https://github.com/deepseek-ai", "Code"),
            ]
        ));

        let real = vec![
            raw(
                "BRIGHT: A Realistic and Challenging Benchmark",
                "https://arxiv.org/abs/2407.12883",
                "Reasoning-intensive retrieval benchmark",
            ),
            raw(
                "xlang-ai/BRIGHT",
                "https://github.com/xlang-ai/BRIGHT",
                "Benchmark",
            ),
            raw(
                "BRIGHT Dataset",
                "https://huggingface.co/datasets/xlangai/BRIGHT",
                "Retrieval",
            ),
        ];
        assert!(!looks_like_first_word_decoy(
            "BRIGHT A Realistic and Challenging Benchmark for Retrieval",
            &real
        ));
    }

    #[test]
    fn relevance_multiplier_rewards_multi_term_matches() {
        let p = QueryPlan::parse("DeepSeek search API pricing count need_content");
        let good = p.relevance_multiplier(
            "Search & Fetch API Pricing | DeepSeek API Docs",
            "https://api-docs.deepseek.com/guides/search/",
            "pricing count need_content billing",
        );
        let decoy = p.relevance_multiplier(
            "DeepSeek | Into the Unknown",
            "https://www.deepseek.com/",
            "AI assistant homepage",
        );
        assert!(good > 1.1, "good={good}");
        assert!(decoy < 0.3, "decoy={decoy}");

        assert!(QueryPlan::parse("deepseek-harness").github_should_run_unauthenticated());
        assert!(QueryPlan::parse("tokio-rs/tokio").github_should_run_unauthenticated());
        assert!(QueryPlan::parse("rust browser github").github_should_run_unauthenticated());
        assert!(
            !QueryPlan::parse("Tavily basic advanced search API credits pricing")
                .github_should_run_unauthenticated()
        );
    }
}
