//! Generic session-scoped network event watcher (`POST /session/:id/net-watch`).
//!
//! Records hits when observed document, subresource, or script-initiated
//! requests match armed URL / status / optional body substring rules.

use serde_json::{json, Value};

const MAX_HITS: usize = 256;

#[derive(Debug, Clone)]
pub struct NetWatchRule {
    pub id: String,
    pub url_contains: String,
    pub status_min: Option<u16>,
    pub status_max: Option<u16>,
    pub body_contains: Option<String>,
}

impl NetWatchRule {
    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let id = obj.get("id").and_then(Value::as_str)?.trim().to_string();
        let url_contains = obj
            .get("url_contains")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if id.is_empty() || url_contains.is_empty() {
            return None;
        }
        let status_min = obj
            .get("status_min")
            .and_then(Value::as_u64)
            .and_then(|n| u16::try_from(n).ok());
        let status_max = obj
            .get("status_max")
            .and_then(Value::as_u64)
            .and_then(|n| u16::try_from(n).ok());
        let body_contains = obj
            .get("body_contains")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Some(Self {
            id,
            url_contains,
            status_min,
            status_max,
            body_contains,
        })
    }

    fn matches(&self, url: &str, status: u16, body: Option<&[u8]>) -> bool {
        if !url.contains(&self.url_contains) {
            return false;
        }
        if let Some(min) = self.status_min {
            if status < min {
                return false;
            }
        }
        if let Some(max) = self.status_max {
            if status > max {
                return false;
            }
        }
        if let Some(ref needle) = self.body_contains {
            let Some(bytes) = body else {
                return false;
            };
            let text = String::from_utf8_lossy(bytes);
            if !text.contains(needle.as_str()) {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone)]
pub struct NetWatchHit {
    pub rule_id: String,
    pub url: String,
    pub status: u16,
    pub ts_ms: u64,
}

impl NetWatchHit {
    pub fn to_json(&self) -> Value {
        json!({
            "rule_id": self.rule_id,
            "url": self.url,
            "status": self.status,
            "ts_ms": self.ts_ms,
        })
    }
}

#[derive(Debug, Default)]
pub struct NetWatch {
    rules: Vec<NetWatchRule>,
    hits: Vec<NetWatchHit>,
}

impl NetWatch {
    pub fn set_rules(&mut self, rules: Vec<NetWatchRule>) -> usize {
        self.rules = rules;
        self.hits.clear();
        self.rules.len()
    }

    pub fn set_rules_json(&mut self, raw: &Value) -> usize {
        let rules = raw
            .as_array()
            .map(|arr| arr.iter().filter_map(NetWatchRule::from_json).collect())
            .unwrap_or_default();
        self.set_rules(rules)
    }

    pub fn observe(&mut self, url: &str, status: u16, body: Option<&[u8]>) {
        if self.rules.is_empty() || self.hits.len() >= MAX_HITS {
            return;
        }
        let ts_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        for rule in &self.rules {
            if self.hits.len() >= MAX_HITS {
                break;
            }
            if rule.matches(url, status, body) {
                self.hits.push(NetWatchHit {
                    rule_id: rule.id.clone(),
                    url: url.to_string(),
                    status,
                    ts_ms,
                });
            }
        }
    }

    pub fn peek_hits_json(&self) -> Vec<Value> {
        self.hits.iter().map(NetWatchHit::to_json).collect()
    }

    pub fn take_hits_json(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.hits)
            .into_iter()
            .map(|h| h.to_json())
            .collect()
    }
}
