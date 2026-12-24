// Adapted from moli-wpt-compat (Apache-2.0 OR MIT, Copyright 2026 Moli contributors);
// modified for Diting standalone WPT runner.
use crate::manifest::{
    ExpectedStatus, WptExpectation, WptManifestAction, WptManifestDragDirectory, WptManifestTest,
    load_expected, load_manifest_case, load_selected_manifest,
};
use crate::report::{WptActualStatus, WptCaseRun, WptPageReport, WptSubtest};
use crate::server::WptFixtureServer;
use anyhow::{Context, Result, anyhow};
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WptWaitUntil {
    DomContentLoaded,
    Load,
    NetworkIdle,
    DomStable,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WptCaseEvaluation {
    pub actual: WptActualStatus,
    pub failures: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct WptCasePlan {
    pub test: WptManifestTest,
    pub expected: WptExpectation,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WptCaseRequest {
    pub url: String,
    pub wait_until: WptWaitUntil,
    pub timeout: Duration,
    pub actions: Vec<WptManifestAction>,
    pub proxy_server: Option<String>,
    pub proxy_bypass_list: Option<String>,
}

#[derive(Debug, Clone)]
pub enum WptCasePlanAction {
    Skip(Box<WptCaseRun>),
    Execute(Box<WptCasePlan>),
}

pub const WPT_REPORT_COMPLETE_EXPRESSION: &str = r#"
window.__moliWptReport &&
window.__moliWptReport.complete === true &&
(
  (Array.isArray(window.__moliWptReport.tests) &&
    window.__moliWptReport.tests.length > 0) ||
  window.__moliWptReport.status?.status !== "OK"
)
"#;

const COLLECT_WPT_REPORT_SNAPSHOT_EXPRESSION: &str = r#"
JSON.stringify(window.__moliWptReport || {
  complete: false,
  status: {
    status: "ERROR",
    message: "window.__moliWptReport is unavailable"
  },
  tests: []
})
"#;

pub fn collect_wpt_report_snapshot_expression() -> &'static str {
    COLLECT_WPT_REPORT_SNAPSHOT_EXPRESSION
}

fn validate_supported_manifest_entry(test: &WptManifestTest) -> Result<()> {
    if !matches!(
        test.test_type.as_str(),
        "testharness" | "idlharness" | "crashtest"
    ) {
        return Err(anyhow!(
            "unsupported WPT test type '{}' for {}",
            test.test_type,
            test.id
        ));
    }
    if test.test_type == "crashtest" && test.global != "window" {
        return Err(anyhow!(
            "load-driven crashtests require the Window global for {}",
            test.id
        ));
    }
    if !matches!(test.global.as_str(), "window" | "worker" | "sharedworker") {
        return Err(anyhow!(
            "unsupported WPT global '{}' for {}",
            test.global,
            test.id
        ));
    }
    if test.notes.trim().is_empty() {
        return Err(anyhow!("WPT case {} is missing manifest notes", test.id));
    }
    if test.requires_source_metadata()
        && test
            .source_path
            .as_deref()
            .is_none_or(|path| path.trim().is_empty())
    {
        return Err(anyhow!(
            "WPT case {} uses an upstream source but is missing source_path",
            test.id
        ));
    }
    if test.requires_source_metadata()
        && test
            .source_commit
            .as_deref()
            .is_none_or(|commit| commit.trim().is_empty())
    {
        return Err(anyhow!(
            "WPT case {} uses an upstream source but is missing source_commit",
            test.id
        ));
    }
    for (index, action) in test.actions.iter().enumerate() {
        match action {
            WptManifestAction::Evaluate { expression } if expression.trim().is_empty() => {
                return Err(anyhow!(
                    "WPT case {} has empty evaluate action at index {}",
                    test.id,
                    index
                ));
            }
            WptManifestAction::InsertText { text } if text.is_empty() => {
                return Err(anyhow!(
                    "WPT case {} has empty insert-text action at index {}",
                    test.id,
                    index
                ));
            }
            WptManifestAction::Delay { ms } if *ms == 0 => {
                return Err(anyhow!(
                    "WPT case {} has zero-ms delay action at index {}",
                    test.id,
                    index
                ));
            }
            WptManifestAction::DispatchDrag {
                event,
                x,
                y,
                modifiers,
                items,
                files,
                directories,
                ..
            } => {
                if event.trim().is_empty() {
                    return Err(anyhow!(
                        "WPT case {} has empty dispatch-drag event at index {}",
                        test.id,
                        index
                    ));
                }
                if !x.is_finite() || !y.is_finite() {
                    return Err(anyhow!(
                        "WPT case {} has non-finite dispatch-drag coordinates at index {}",
                        test.id,
                        index
                    ));
                }
                if modifiers & !0b1111 != 0 {
                    return Err(anyhow!(
                        "WPT case {} has unsupported dispatch-drag modifiers at index {}",
                        test.id,
                        index
                    ));
                }
                for item in items {
                    if item.mime_type.trim().is_empty() {
                        return Err(anyhow!(
                            "WPT case {} has dispatch-drag item with empty MIME type at index {}",
                            test.id,
                            index
                        ));
                    }
                }
                for file in files {
                    if file.name.trim().is_empty() || file.mime_type.trim().is_empty() {
                        return Err(anyhow!(
                            "WPT case {} has dispatch-drag file with empty name or MIME type at index {}",
                            test.id,
                            index
                        ));
                    }
                }
                for directory in directories {
                    validate_drag_directory(test, index, directory)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_drag_directory(
    test: &WptManifestTest,
    action_index: usize,
    directory: &WptManifestDragDirectory,
) -> Result<()> {
    if directory.name.trim().is_empty() {
        return Err(anyhow!(
            "WPT case {} has dispatch-drag directory with empty name at index {}",
            test.id,
            action_index
        ));
    }
    for file in &directory.files {
        if file.name.trim().is_empty() || file.mime_type.trim().is_empty() {
            return Err(anyhow!(
                "WPT case {} has dispatch-drag directory file with empty name or MIME type at index {}",
                test.id,
                action_index
            ));
        }
    }
    if let Some(generated) = &directory.generated_files
        && (generated.count == 0
            || generated.name_prefix.trim().is_empty()
            || generated.mime_type.trim().is_empty())
    {
        return Err(anyhow!(
            "WPT case {} has invalid dispatch-drag generated directory files at index {}",
            test.id,
            action_index
        ));
    }
    for child in &directory.directories {
        validate_drag_directory(test, action_index, child)?;
    }
    Ok(())
}

fn wait_until_for(test: &WptManifestTest) -> Result<WptWaitUntil> {
    match test.wait_until.as_str() {
        "domcontentloaded" => Ok(WptWaitUntil::DomContentLoaded),
        "load" => Ok(WptWaitUntil::Load),
        "networkidle" => Ok(WptWaitUntil::NetworkIdle),
        "domstable" => Ok(WptWaitUntil::DomStable),
        "done" => Ok(WptWaitUntil::Done),
        other => Err(anyhow!(
            "unsupported wait_until '{other}' for WPT case {}",
            test.id
        )),
    }
}

fn timeout_for(test: &WptManifestTest) -> Duration {
    Duration::from_millis(test.timeout_ms)
}

fn resolve_expectation(
    expectations: &BTreeMap<String, WptExpectation>,
    test: &WptManifestTest,
) -> WptExpectation {
    expectations
        .get(&test.id)
        .cloned()
        .unwrap_or(WptExpectation {
            status: if test.status == "pass" {
                ExpectedStatus::Pass
            } else {
                ExpectedStatus::Fail
            },
            reason: String::new(),
        })
}

fn plan_case_runs(
    tests: Vec<WptManifestTest>,
    expectations: &BTreeMap<String, WptExpectation>,
) -> Vec<WptCasePlan> {
    tests
        .into_iter()
        .map(|test| WptCasePlan {
            expected: resolve_expectation(expectations, &test),
            test,
        })
        .collect()
}

pub fn load_selected_case_plans() -> Result<Vec<WptCasePlan>> {
    let manifest = load_selected_manifest()?;
    let expectations = load_expected()?;
    Ok(plan_case_runs(manifest, &expectations))
}

pub fn load_case_plan(case_id: &str) -> Result<Option<WptCasePlan>> {
    let Some(test) = load_manifest_case(case_id)? else {
        return Ok(None);
    };
    let expectations = load_expected()?;
    Ok(Some(WptCasePlan {
        expected: resolve_expectation(&expectations, &test),
        test,
    }))
}

pub fn prepare_case_plan(plan: WptCasePlan) -> Result<WptCasePlanAction> {
    if plan.expected.status == ExpectedStatus::Skip {
        return Ok(WptCasePlanAction::Skip(Box::new(skipped_case_run(
            plan.test,
            plan.expected,
        ))));
    }

    validate_supported_manifest_entry(&plan.test)?;
    Ok(WptCasePlanAction::Execute(Box::new(plan)))
}

pub fn case_request(server: &WptFixtureServer, test: &WptManifestTest) -> Result<WptCaseRequest> {
    Ok(WptCaseRequest {
        url: server.case_url(test),
        wait_until: wait_until_for(test)?,
        timeout: timeout_for(test),
        actions: test.actions.clone(),
        proxy_server: None,
        proxy_bypass_list: None,
    })
}

fn skipped_case_run(test: WptManifestTest, expected: WptExpectation) -> WptCaseRun {
    WptCaseRun {
        id: test.id,
        upstream: test.upstream,
        upstream_commit: test.upstream_commit,
        local_path: test.local_path,
        tags: test.tags,
        expected: expected.status,
        expected_reason: expected.reason,
        actual: WptActualStatus::Skipped,
        subtests_passed: 0,
        subtests_total: 0,
        failures: Vec::new(),
        harness_status: "SKIP".to_owned(),
        harness_message: None,
        duration_ms: 0,
        subtests: Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn completed_case_run(
    test: WptManifestTest,
    expected: WptExpectation,
    actual: WptActualStatus,
    subtests_passed: usize,
    subtests_total: usize,
    failures: Vec<String>,
    harness_status: String,
    harness_message: Option<String>,
    subtests: Vec<WptSubtest>,
) -> WptCaseRun {
    WptCaseRun {
        id: test.id,
        upstream: test.upstream,
        upstream_commit: test.upstream_commit,
        local_path: test.local_path,
        tags: test.tags,
        expected: expected.status,
        expected_reason: expected.reason,
        actual,
        subtests_passed,
        subtests_total,
        failures,
        harness_status,
        harness_message,
        duration_ms: 0,
        subtests,
    }
}

fn evaluate_case_report(
    page_report: &WptPageReport,
    script_failures: Vec<String>,
) -> WptCaseEvaluation {
    let mut failures = page_report.failure_messages();
    failures.extend(script_failures);
    let actual = if page_report.passed() && failures.is_empty() {
        WptActualStatus::Pass
    } else {
        WptActualStatus::Fail
    };

    WptCaseEvaluation { actual, failures }
}

fn completed_case_run_from_report(
    test: WptManifestTest,
    expected: WptExpectation,
    page_report: &WptPageReport,
    script_failures: Vec<String>,
) -> WptCaseRun {
    let subtests_total = page_report.tests.len();
    let subtests_passed = page_report
        .tests
        .iter()
        .filter(|t| t.status == "PASS")
        .count();
    let evaluation = evaluate_case_report(page_report, script_failures);
    let harness_status = if page_report.complete {
        page_report.status.status.clone()
    } else if page_report.status.status == "PENDING" {
        "TIMEOUT".to_owned()
    } else {
        page_report.status.status.clone()
    };
    let harness_message = if page_report.status.message.trim().is_empty() {
        None
    } else {
        Some(page_report.status.message.clone())
    };
    completed_case_run(
        test,
        expected,
        evaluation.actual,
        subtests_passed,
        subtests_total,
        evaluation.failures,
        harness_status,
        harness_message,
        page_report.tests.clone(),
    )
}

pub fn completed_case_plan_from_report(
    plan: WptCasePlan,
    page_report: &WptPageReport,
    script_failures: Vec<String>,
) -> WptCaseRun {
    completed_case_run_from_report(plan.test, plan.expected, page_report, script_failures)
}

pub fn decode_page_report_value(value: &serde_json::Value) -> Result<WptPageReport> {
    let raw = value
        .get("value")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            anyhow!(
                "WPT report expression did not return a string payload: {}",
                value
            )
        })?;
    serde_json::from_str(raw).context("failed to decode WPT page report")
}

pub fn load_all_case_plans_including_excluded() -> Result<Vec<WptCasePlan>> {
    let manifest = crate::manifest::load_all_manifest_including_excluded()?;
    let expectations = load_expected()?;
    Ok(plan_case_runs(manifest, &expectations))
}
