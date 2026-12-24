// Adapted from moli-wpt-compat (Apache-2.0 OR MIT, Copyright 2026 Moli contributors);
// modified for Diting standalone external-fixture WPT runner.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub mod bridge;
pub mod manifest;
mod meta;
pub mod report;
pub mod runner;
pub mod server;
pub mod upstream;
pub mod upstream_filter;
mod upstream_native;
pub mod wptreport;

pub fn resolve_wpt_fixture_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        if let Ok(val) = std::env::var("DITING_WPT_FIXTURES_DIR") {
            let p = PathBuf::from(val.trim());
            if p.is_dir() {
                return p;
            }
        }
        for fixed in [
            "/tmp/moli_tests/moli_repo/moli-wpt-compat/fixtures/wpt",
            "/tmp/diting_wpt_runner/fixtures/wpt",
        ] {
            let p = PathBuf::from(fixed);
            if has_wpt_manifest(&p) && p.join("upstream").exists() {
                return p;
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            for anc in cwd.ancestors() {
                for rel in ["moli-wpt-compat/fixtures/wpt", "fixtures/wpt"] {
                    let cand = anc.join(rel);
                    if has_wpt_manifest(&cand) {
                        return cand;
                    }
                }
            }
        }
        PathBuf::from("/tmp/moli_tests/moli_repo/moli-wpt-compat/fixtures/wpt")
    })
    .as_path()
}

fn has_wpt_manifest(dir: &Path) -> bool {
    (dir.join("manifest.toml").is_file() && dir.join("expected.toml").is_file())
        || (dir.join("manifest.json").is_file() && dir.join("expected.json").is_file())
}

pub use manifest::{
    COMPOSITOR_BEHAVIOR_TAG, DEFAULT_EXCLUDED_WPT_TAGS, ExpectedStatus, HARNESS_BLOCKED_TAG,
    LAYOUT_GEOMETRY_BEHAVIOR_TAG, MEDIA_FIDELITY_BEHAVIOR_TAG, REAL_LAYOUT_BEHAVIOR_TAG,
    VISUAL_RENDERING_BEHAVIOR_TAG, WptExpectation, WptManifestAction, WptManifestDragDirectory,
    WptManifestDragFile, WptManifestDragItem, WptManifestOrigin, WptManifestScope,
    WptManifestSource, WptManifestSuite, WptManifestTest, load_all_manifest_including_excluded,
    load_expected, load_manifest_case, load_selected_manifest, load_selected_manifest_from_str,
    parse_case_filter, parse_expected, parse_manifest, parse_tag_filter, select_manifest_tests,
};
pub use report::{
    WptActualStatus, WptCaseRun, WptOverallStatus, WptPageReport, WptRunCategory, WptSubtest,
    WptSuiteReport, WptSuiteSummary, WptTagSummary,
};
pub use runner::{
    WPT_REPORT_COMPLETE_EXPRESSION, WptCasePlan, WptCasePlanAction, WptCaseRequest, WptWaitUntil,
    case_request, collect_wpt_report_snapshot_expression, completed_case_plan_from_report,
    decode_page_report_value, load_all_case_plans_including_excluded, load_case_plan,
    load_selected_case_plans, prepare_case_plan,
};
pub use server::WptFixtureServer;
pub use wptreport::{
    WptReportDocument, WptReportResult, WptReportRunInfo, WptReportSubtest, build_wptreport,
    host_wpt_os, write_wptreport,
};
