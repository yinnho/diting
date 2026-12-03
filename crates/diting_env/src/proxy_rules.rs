//! Priority-ordered proxy routing rules (inspired by ProxyMaster's rule table).
//!
//! Loaded once from `DITING_PROXY_RULES` (file path or inline JSON array) or
//! `app_data_dir/proxy-rules.json` (skipped when `DITING_EPHEMERAL=1`).
//!
//! Supported rule types:
//! - `"domain"`: exact host or domain suffix (optional leading `*.` or `.`)
//! - `"exact"`: exact host match only
//! - `"wildcard"` / `"url"`: `*` and `?` glob match against the full URL
//!
//! Supported actions:
//! - `"direct"`: always connect directly
//! - `"proxy"`: always route through `DITING_PROXY`
//! - `"race"`: hedged race (prefer direct, hedge proxy after `DITING_ROUTE_HEDGE_MS`)
//!
//! Lower `priority` numbers win (default `100`).

use std::path::PathBuf;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleAction {
    Direct,
    Proxy,
    Race,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleKind {
    Domain,
    Exact,
    Wildcard,
    Url,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyRule {
    #[serde(default)]
    pub name: String,
    #[serde(rename = "type")]
    pub kind: RuleKind,
    pub pattern: String,
    pub action: RuleAction,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_priority() -> i32 {
    100
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Default)]
pub struct RuleSet {
    rules: Vec<ProxyRule>,
}

impl RuleSet {
    pub fn from_rules(mut rules: Vec<ProxyRule>) -> Self {
        rules.retain(|r| r.enabled && !r.pattern.trim().is_empty());
        rules.sort_by_key(|r| r.priority);
        Self { rules }
    }

    pub fn parse_json(raw: &str) -> Result<Self, serde_json::Error> {
        let rules: Vec<ProxyRule> = serde_json::from_str(raw)?;
        Ok(Self::from_rules(rules))
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Return the highest-priority matching rule's action for `url`.
    pub fn match_url(&self, url: &str) -> Option<RuleAction> {
        if self.rules.is_empty() {
            return None;
        }
        let host_lower = url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()));
        for rule in &self.rules {
            let matched = match rule.kind {
                RuleKind::Domain => host_lower
                    .as_deref()
                    .is_some_and(|h| match_domain(h, &rule.pattern)),
                RuleKind::Exact => host_lower
                    .as_deref()
                    .is_some_and(|h| h == rule.pattern.trim().to_ascii_lowercase()),
                RuleKind::Wildcard | RuleKind::Url => wildcard_match(url, &rule.pattern),
            };
            if matched {
                return Some(rule.action);
            }
        }
        None
    }
}

/// Match `host_lower` against a domain rule pattern (`example.com`, `.example.com`,
/// or `*.example.com`). Suffix matches respect dot boundaries.
pub fn match_domain(host_lower: &str, pattern: &str) -> bool {
    let pat = pattern.trim().to_ascii_lowercase();
    let domain = pat
        .strip_prefix("*.")
        .or_else(|| pat.strip_prefix('.'))
        .unwrap_or(&pat);
    if domain.is_empty() {
        return false;
    }
    host_lower == domain
        || host_lower
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// Iterative glob matcher supporting `*` (any sequence of chars) and `?`
/// (any single char), case-insensitive on ASCII. Zero regex dependency and
/// guaranteed O(n * m) worst-case without backtracking blowups.
pub fn wildcard_match(text: &str, pattern: &str) -> bool {
    let t: Vec<u8> = text
        .as_bytes()
        .iter()
        .map(|b| b.to_ascii_lowercase())
        .collect();
    let p: Vec<u8> = pattern
        .trim()
        .as_bytes()
        .iter()
        .map(|b| b.to_ascii_lowercase())
        .collect();
    let (mut ti, mut pi) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
            ti += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn rules_path() -> Option<PathBuf> {
    if let Ok(val) = std::env::var("DITING_PROXY_RULES") {
        let trimmed = val.trim();
        if !trimmed.is_empty() && !trimmed.starts_with('[') {
            return Some(PathBuf::from(trimmed));
        }
    }
    if crate::env_knobs::ephemeral() {
        return None;
    }
    crate::env_knobs::app_data_dir().map(|d| d.join("proxy-rules.json"))
}

fn load_rules() -> RuleSet {
    if let Ok(val) = std::env::var("DITING_PROXY_RULES") {
        let trimmed = val.trim();
        if trimmed.starts_with('[') {
            return RuleSet::parse_json(trimmed).unwrap_or_default();
        }
    }
    let Some(path) = rules_path() else {
        return RuleSet::default();
    };
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return RuleSet::default();
    };
    RuleSet::parse_json(&raw).unwrap_or_default()
}

static RULES: OnceLock<RuleSet> = OnceLock::new();

/// Match `url` against the process-global priority ruleset.
pub fn match_url(url: &str) -> Option<RuleAction> {
    RULES.get_or_init(load_rules).match_url(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_and_wildcard_matching() {
        assert!(match_domain("google.com", "*.google.com"));
        assert!(match_domain("www.google.com", "*.google.com"));
        assert!(!match_domain("notgoogle.com", "*.google.com"));
        assert!(match_domain("cdn.jsdelivr.net", "cdn.jsdelivr.net"));
        assert!(wildcard_match(
            "https://api.example.com/v1/items?a=1",
            "https://*.example.com/v1/*"
        ));
        assert!(!wildcard_match(
            "https://api.example.org/v1/items",
            "https://*.example.com/v1/*"
        ));
    }

    #[test]
    fn priority_order_and_enabled_filter() {
        let raw = r#"[
            {"type": "domain", "pattern": "*.example.com", "action": "proxy", "priority": 50},
            {"type": "exact", "pattern": "fast.example.com", "action": "direct", "priority": 10},
            {"type": "domain", "pattern": "disabled.example.com", "action": "direct", "priority": 1, "enabled": false},
            {"type": "wildcard", "pattern": "https://race.test/*", "action": "race", "priority": 20}
        ]"#;
        let set = RuleSet::parse_json(raw).expect("valid rules JSON");
        assert_eq!(
            set.match_url("https://fast.example.com/app.js"),
            Some(RuleAction::Direct)
        );
        assert_eq!(
            set.match_url("https://api.example.com/data"),
            Some(RuleAction::Proxy)
        );
        assert_eq!(
            set.match_url("https://disabled.example.com/"),
            Some(RuleAction::Proxy)
        );
        assert_eq!(
            set.match_url("https://race.test/index.html"),
            Some(RuleAction::Race)
        );
        assert_eq!(set.match_url("https://other.org/"), None);
    }
}
