//! Standard `wptreport.json` (`wpt.fyi` / `wptrunner --log-wptreport`) serializer.
//!
//! Emits the exact top-level schema consumed by `wpt.fyi`, `wptreport` CLI tools,
//! and cross-engine diff scripts (`run_info`, `time_start`, `time_end`, `results[]`
//! with per-test `status`, `message`, `duration`, and `subtests[]`).

use crate::report::{WptActualStatus, WptCaseRun, WptSuiteReport};
use anyhow::{Context, Result};
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WptReportRunInfo {
    pub product: String,
    pub browser_version: String,
    pub revision: String,
    pub os: String,
    pub processor: String,
    pub bits: u32,
    pub debug: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WptReportSubtest {
    pub name: String,
    pub status: String,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WptReportResult {
    pub test: String,
    pub status: String,
    pub message: Option<String>,
    pub duration: u64,
    pub subtests: Vec<WptReportSubtest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WptReportDocument {
    pub run_info: WptReportRunInfo,
    pub time_start: u64,
    pub time_end: u64,
    pub results: Vec<WptReportResult>,
}

pub fn host_wpt_os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "mac",
        "windows" => "win",
        other => other,
    }
}

pub fn normalize_test_path(run: &WptCaseRun) -> String {
    let raw = if !run.upstream.trim().is_empty() {
        run.upstream.trim()
    } else {
        run.id.trim()
    };
    if raw.starts_with('/') {
        raw.to_owned()
    } else {
        format!("/{raw}")
    }
}

pub fn normalize_harness_status(run: &WptCaseRun) -> String {
    if run.actual == WptActualStatus::Skipped {
        return "SKIP".to_owned();
    }
    let upper = run.harness_status.trim().to_ascii_uppercase();
    match upper.as_str() {
        "OK" | "PASS" | "ERROR" | "TIMEOUT" | "CRASH" | "PRECONDITION_FAILED" | "SKIP" => upper,
        _ => {
            if run.actual == WptActualStatus::Pass {
                "OK".to_owned()
            } else {
                let first = run.failures.first().map(String::as_str).unwrap_or("");
                let lower = first.to_ascii_lowercase();
                if lower.contains("timed out") || lower.contains("hard cap") {
                    "TIMEOUT".to_owned()
                } else if lower.contains("exited")
                    || lower.contains("crashed")
                    || lower.contains("broken pipe")
                    || lower.contains("connection reset")
                {
                    "CRASH".to_owned()
                } else {
                    "ERROR".to_owned()
                }
            }
        }
    }
}

pub fn normalize_subtest_status(raw: &str) -> String {
    let upper = raw.trim().to_ascii_uppercase();
    match upper.as_str() {
        "PASS" | "FAIL" | "TIMEOUT" | "NOTRUN" | "PRECONDITION_FAILED" => upper,
        _ => "FAIL".to_owned(),
    }
}

pub fn build_wptreport(
    report: &WptSuiteReport,
    run_info: WptReportRunInfo,
    time_start: u64,
    time_end: u64,
) -> WptReportDocument {
    let results = report
        .runs()
        .iter()
        .map(|run| {
            let status = normalize_harness_status(run);
            let message = run
                .harness_message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    if status != "OK" && status != "PASS" && status != "SKIP" {
                        run.failures
                            .first()
                            .map(|s| s.trim())
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    } else {
                        None
                    }
                });
            let subtests = run
                .subtests
                .iter()
                .map(|sub| WptReportSubtest {
                    name: sub.name.clone(),
                    status: normalize_subtest_status(&sub.status),
                    message: if sub.message.trim().is_empty() {
                        None
                    } else {
                        Some(sub.message.clone())
                    },
                })
                .collect();
            WptReportResult {
                test: normalize_test_path(run),
                status,
                message,
                duration: run.duration_ms,
                subtests,
            }
        })
        .collect();

    WptReportDocument {
        run_info,
        time_start,
        time_end,
        results,
    }
}

pub fn write_wptreport(path: &Path, doc: &WptReportDocument) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create wptreport dir {}", parent.display()))?;
    }
    let payload = serde_json::to_string(doc).context("failed to serialize wptreport.json")?;
    std::fs::write(path, payload + "\n")
        .with_context(|| format!("failed to write wptreport.json to {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExpectedStatus;
    use crate::report::WptSubtest;

    fn sample_run_info() -> WptReportRunInfo {
        WptReportRunInfo {
            product: "diting".to_owned(),
            browser_version: "0.18.4".to_owned(),
            revision: "006e026e82".to_owned(),
            os: "mac".to_owned(),
            processor: "aarch64".to_owned(),
            bits: 64,
            debug: false,
        }
    }

    #[test]
    fn emits_standard_wptreport_schema_with_subtests() {
        let runs = vec![
            WptCaseRun {
                id: "url/url-constructor.any.html".to_owned(),
                upstream: "/url/url-constructor.any.html".to_owned(),
                upstream_commit: "006e026e82".to_owned(),
                local_path: "upstream/url/url-constructor.any.js".to_owned(),
                tags: vec!["url".to_owned()],
                expected: ExpectedStatus::Pass,
                expected_reason: String::new(),
                actual: WptActualStatus::Pass,
                subtests_passed: 2,
                subtests_total: 2,
                failures: Vec::new(),
                harness_status: "OK".to_owned(),
                harness_message: None,
                duration_ms: 42,
                subtests: vec![
                    WptSubtest {
                        name: "Parsing http://example.com".to_owned(),
                        status: "PASS".to_owned(),
                        message: String::new(),
                    },
                    WptSubtest {
                        name: "Parsing relative URL".to_owned(),
                        status: "PASS".to_owned(),
                        message: String::new(),
                    },
                ],
            },
            WptCaseRun {
                id: "dom/nodes/fail.html".to_owned(),
                upstream: "dom/nodes/fail.html".to_owned(),
                upstream_commit: "006e026e82".to_owned(),
                local_path: "upstream/dom/nodes/fail.html".to_owned(),
                tags: vec!["dom".to_owned()],
                expected: ExpectedStatus::Pass,
                expected_reason: String::new(),
                actual: WptActualStatus::Fail,
                subtests_passed: 0,
                subtests_total: 1,
                failures: vec!["t1: FAIL: expected 1 got 2".to_owned()],
                harness_status: "OK".to_owned(),
                harness_message: None,
                duration_ms: 19,
                subtests: vec![WptSubtest {
                    name: "t1".to_owned(),
                    status: "FAIL".to_owned(),
                    message: "expected 1 got 2".to_owned(),
                }],
            },
            WptCaseRun {
                id: "workers/hang.html".to_owned(),
                upstream: "/workers/hang.html".to_owned(),
                upstream_commit: "006e026e82".to_owned(),
                local_path: "upstream/workers/hang.html".to_owned(),
                tags: vec!["workers".to_owned()],
                expected: ExpectedStatus::Pass,
                expected_reason: String::new(),
                actual: WptActualStatus::Fail,
                subtests_passed: 0,
                subtests_total: 0,
                failures: vec!["case exceeded hard cap of 49000ms".to_owned()],
                harness_status: "TIMEOUT".to_owned(),
                harness_message: Some("case exceeded hard cap of 49000ms".to_owned()),
                duration_ms: 49_000,
                subtests: Vec::new(),
            },
        ];

        let suite = WptSuiteReport::new(runs);
        let doc = build_wptreport(
            &suite,
            sample_run_info(),
            1_700_000_000_000,
            1_700_000_050_000,
        );
        let val = serde_json::to_value(&doc).expect("serialize wptreport");

        assert_eq!(val["run_info"]["product"], "diting");
        assert_eq!(val["run_info"]["browser_version"], "0.18.4");
        assert_eq!(val["time_start"], 1_700_000_000_000u64);
        assert_eq!(val["time_end"], 1_700_000_050_000u64);
        assert_eq!(val["results"].as_array().unwrap().len(), 3);

        assert_eq!(val["results"][0]["test"], "/url/url-constructor.any.html");
        assert_eq!(val["results"][0]["status"], "OK");
        assert!(val["results"][0]["message"].is_null());
        assert_eq!(val["results"][0]["duration"], 42);
        assert_eq!(val["results"][0]["subtests"][0]["status"], "PASS");
        assert!(val["results"][0]["subtests"][0]["message"].is_null());

        // Leading slash normalized automatically
        assert_eq!(val["results"][1]["test"], "/dom/nodes/fail.html");
        assert_eq!(val["results"][1]["status"], "OK");
        assert_eq!(val["results"][1]["subtests"][0]["status"], "FAIL");
        assert_eq!(
            val["results"][1]["subtests"][0]["message"],
            "expected 1 got 2"
        );

        assert_eq!(val["results"][2]["status"], "TIMEOUT");
        assert_eq!(
            val["results"][2]["message"],
            "case exceeded hard cap of 49000ms"
        );
    }
}
