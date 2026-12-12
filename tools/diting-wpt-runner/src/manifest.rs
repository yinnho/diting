// Adapted from moli-wpt-compat (Apache-2.0 OR MIT, Copyright 2026 Moli contributors);
// modified for Diting runtime external-fixture manifest loading.
use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

fn load_json_or_toml_file(stem: &str) -> Result<String> {
    let root = crate::resolve_wpt_fixture_root();
    let json_path = root.join(format!("{stem}.json"));
    if json_path.is_file() {
        return std::fs::read_to_string(&json_path)
            .with_context(|| format!("failed to read {}", json_path.display()));
    }
    let fallback_json =
        Path::new("/tmp/diting_wpt_runner/fixtures/wpt").join(format!("{stem}.json"));
    if root == Path::new("/tmp/moli_tests/moli_repo/moli-wpt-compat/fixtures/wpt")
        && fallback_json.is_file()
    {
        return std::fs::read_to_string(&fallback_json)
            .with_context(|| format!("failed to read {}", fallback_json.display()));
    }
    let toml_path = root.join(format!("{stem}.toml"));
    if toml_path.is_file() {
        let python = [
            "/opt/homebrew/bin/python3",
            "/usr/local/bin/python3",
            "python3",
        ]
        .into_iter()
        .find(|cand| {
            Command::new(cand)
                .args([
                    "-S",
                    "-c",
                    "import sys; raise SystemExit(0 if sys.version_info >= (3, 11) else 1)",
                ])
                .status()
                .is_ok_and(|s| s.success())
        })
        .unwrap_or("python3");
        let out = Command::new(python)
            .args([
                "-S",
                "-c",
                "import sys, json, tomllib; print(json.dumps(tomllib.load(open(sys.argv[1], 'rb'))))",
            ])
            .arg(&toml_path)
            .output()
            .with_context(|| format!("failed to spawn python3 for {}", toml_path.display()))?;
        if !out.status.success() {
            anyhow::bail!(
                "failed to convert {} via python3 tomllib: {}",
                toml_path.display(),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        return String::from_utf8(out.stdout).context("invalid UTF-8 from tomllib JSON dump");
    }
    anyhow::bail!(
        "WPT {stem}.json / {stem}.toml not found under {} (set --fixtures-dir or DITING_WPT_FIXTURES_DIR)",
        root.display()
    )
}

fn raw_manifest_str() -> Result<&'static str> {
    static CACHE: OnceLock<String> = OnceLock::new();
    if let Some(s) = CACHE.get() {
        return Ok(s.as_str());
    }
    let loaded = load_json_or_toml_file("manifest")?;
    Ok(CACHE.get_or_init(|| loaded).as_str())
}

fn raw_expected_str() -> Result<&'static str> {
    static CACHE: OnceLock<String> = OnceLock::new();
    if let Some(s) = CACHE.get() {
        return Ok(s.as_str());
    }
    let loaded = load_json_or_toml_file("expected")?;
    Ok(CACHE.get_or_init(|| loaded).as_str())
}
pub const LAYOUT_GEOMETRY_BEHAVIOR_TAG: &str = "layout-geometry-behavior";
pub const VISUAL_RENDERING_BEHAVIOR_TAG: &str = "visual-rendering-behavior";
pub const REAL_LAYOUT_BEHAVIOR_TAG: &str = "real-layout-behavior";
pub const COMPOSITOR_BEHAVIOR_TAG: &str = "compositor-behavior";
pub const MEDIA_FIDELITY_BEHAVIOR_TAG: &str = "media-fidelity-behavior";
pub const HARNESS_BLOCKED_TAG: &str = "harness-blocked";

pub const DEFAULT_EXCLUDED_WPT_TAGS: &[&str] = &[
    LAYOUT_GEOMETRY_BEHAVIOR_TAG,
    VISUAL_RENDERING_BEHAVIOR_TAG,
    REAL_LAYOUT_BEHAVIOR_TAG,
    COMPOSITOR_BEHAVIOR_TAG,
    MEDIA_FIDELITY_BEHAVIOR_TAG,
    HARNESS_BLOCKED_TAG,
];

#[derive(Debug, Deserialize)]
struct RawManifest {
    #[serde(rename = "test")]
    tests: Vec<WptManifestTest>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WptManifestTest {
    pub id: String,
    pub upstream: String,
    pub upstream_commit: String,
    pub local_path: String,
    #[serde(default)]
    pub query: String,
    #[serde(rename = "type")]
    pub test_type: String,
    pub global: String,
    #[serde(default)]
    pub origin: WptManifestOrigin,
    #[serde(default = "default_status")]
    pub status: String,
    #[serde(default = "default_wait_until")]
    pub wait_until: String,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    pub suite: WptManifestSuite,
    #[serde(default)]
    pub source: Option<WptManifestSource>,
    #[serde(default)]
    pub source_path: Option<String>,
    #[serde(default)]
    pub source_commit: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub actions: Vec<WptManifestAction>,
    #[serde(default)]
    pub notes: String,
}

impl WptManifestTest {
    pub fn effective_source(&self) -> WptManifestSource {
        self.source.unwrap_or(WptManifestSource::Manual)
    }

    pub fn requires_source_metadata(&self) -> bool {
        !matches!(self.effective_source(), WptManifestSource::Manual)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WptManifestSuite {
    Smoke,
    Broad,
    Experimental,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WptManifestSource {
    Manual,
    UpstreamWpt,
    ChromiumWpt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum WptManifestOrigin {
    #[default]
    Trusted,
    Insecure,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum WptManifestAction {
    Evaluate {
        expression: String,
    },
    Delay {
        ms: u64,
    },
    InsertText {
        text: String,
    },
    DispatchDrag {
        event: String,
        x: f64,
        y: f64,
        #[serde(default)]
        modifiers: u8,
        #[serde(default)]
        items: Vec<WptManifestDragItem>,
        #[serde(default)]
        files: Vec<WptManifestDragFile>,
        #[serde(default)]
        directories: Vec<WptManifestDragDirectory>,
        #[serde(default = "default_drag_operations_mask")]
        drag_operations_mask: i32,
    },
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct WptManifestDragItem {
    pub mime_type: String,
    pub data: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct WptManifestDragFile {
    pub name: String,
    pub mime_type: String,
    pub text: String,
    #[serde(default)]
    pub last_modified: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct WptManifestDragDirectory {
    pub name: String,
    #[serde(default)]
    pub files: Vec<WptManifestDragFile>,
    #[serde(default)]
    pub directories: Vec<WptManifestDragDirectory>,
    #[serde(default)]
    pub generated_files: Option<WptManifestGeneratedDragFiles>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct WptManifestGeneratedDragFiles {
    pub count: usize,
    pub name_prefix: String,
    #[serde(default)]
    pub extension: String,
    pub mime_type: String,
    pub text_prefix: String,
    #[serde(default)]
    pub last_modified_start: f64,
}

fn default_drag_operations_mask() -> i32 {
    1
}

#[derive(Debug, Deserialize)]
struct RawExpectedFile {
    #[serde(default)]
    expectations: BTreeMap<String, WptExpectation>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WptExpectation {
    pub status: ExpectedStatus,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExpectedStatus {
    Pass,
    Fail,
    Skip,
}

impl ExpectedStatus {
    pub fn as_report_str(self) -> &'static str {
        match self {
            ExpectedStatus::Pass => "pass",
            ExpectedStatus::Fail => "fail",
            ExpectedStatus::Skip => "skip",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WptManifestScope {
    Smoke,
    Broad,
    Experimental,
    All,
}

impl WptManifestScope {
    pub fn from_env() -> Result<Self> {
        match std::env::var("MOLI_WPT_COMPAT") {
            Ok(value) => Self::parse(&value),
            Err(std::env::VarError::NotPresent) => Ok(Self::All),
            Err(error) => Err(anyhow!("failed to read MOLI_WPT_COMPAT: {error}")),
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value.trim() {
            "" | "all" => Ok(Self::All),
            "smoke" => Ok(Self::Smoke),
            "broad" => Ok(Self::Broad),
            "experimental" => Ok(Self::Experimental),
            other => Err(anyhow!(
                "unsupported MOLI_WPT_COMPAT value '{other}', expected 'smoke', 'broad', 'experimental', or 'all'"
            )),
        }
    }

    fn includes(self, suite: WptManifestSuite) -> bool {
        match self {
            Self::Smoke => suite == WptManifestSuite::Smoke,
            Self::Broad => matches!(suite, WptManifestSuite::Smoke | WptManifestSuite::Broad),
            Self::Experimental | Self::All => true,
        }
    }
}

pub fn parse_manifest(source: &str) -> Result<Vec<WptManifestTest>> {
    let manifest =
        serde_json::from_str::<RawManifest>(source).context("failed to parse WPT manifest")?;
    Ok(manifest.tests)
}

pub fn load_selected_manifest_from_str(source: &str) -> Result<Vec<WptManifestTest>> {
    select_manifest_tests(
        parse_manifest(source)?,
        WptManifestScope::from_env()?,
        parse_tag_filter_from_env()?,
        parse_case_filter_from_env()?,
    )
}

pub fn load_selected_manifest() -> Result<Vec<WptManifestTest>> {
    load_selected_manifest_from_str(raw_manifest_str()?)
}

pub fn load_manifest_case(case_id: &str) -> Result<Option<WptManifestTest>> {
    Ok(parse_manifest(raw_manifest_str()?)?
        .into_iter()
        .find(|test| test.id == case_id))
}

pub fn parse_expected(source: &str) -> Result<BTreeMap<String, WptExpectation>> {
    let expected = serde_json::from_str::<RawExpectedFile>(source)
        .context("failed to parse WPT expected file")?;
    Ok(expected.expectations)
}

pub fn load_expected() -> Result<BTreeMap<String, WptExpectation>> {
    parse_expected(raw_expected_str()?)
}

pub fn parse_tag_filter(value: &str) -> Result<BTreeSet<String>> {
    let tags = value
        .split(',')
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    if !value.trim().is_empty() && tags.is_empty() {
        return Err(anyhow!("MOLI_WPT_TAG did not contain a usable tag"));
    }
    Ok(tags)
}

pub fn parse_case_filter(value: &str) -> Result<BTreeSet<String>> {
    let cases = value
        .split(',')
        .map(str::trim)
        .filter(|case| !case.is_empty())
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    if !value.trim().is_empty() && cases.is_empty() {
        return Err(anyhow!("MOLI_WPT_CASE did not contain a usable case id"));
    }
    Ok(cases)
}

pub fn select_manifest_tests(
    tests: Vec<WptManifestTest>,
    scope: WptManifestScope,
    tag_filter: BTreeSet<String>,
    case_filter: BTreeSet<String>,
) -> Result<Vec<WptManifestTest>> {
    let selected = tests
        .into_iter()
        .filter(|test| scope.includes(test.suite))
        .filter(|test| case_filter.is_empty() || case_filter.contains(&test.id))
        .filter(|test| {
            tag_filter.is_empty() || test.tags.iter().any(|tag| tag_filter.contains(tag))
        })
        .filter(|test| {
            // Some WPT tags describe product-scope or harness areas that are
            // useful to keep in the manifest, but should not drive ordinary
            // nextest health. They remain runnable by exact case id or by the
            // matching explicit-only tag itself.
            !has_default_excluded_tag(test)
                || case_filter.contains(&test.id)
                || has_selected_default_excluded_tag(test, &tag_filter)
        })
        .collect::<Vec<_>>();
    if selected.is_empty() {
        return Err(anyhow!("WPT manifest selection produced no tests"));
    }
    Ok(selected)
}

fn has_default_excluded_tag(test: &WptManifestTest) -> bool {
    test.tags
        .iter()
        .any(|tag| DEFAULT_EXCLUDED_WPT_TAGS.contains(&tag.as_str()))
}

fn has_selected_default_excluded_tag(
    test: &WptManifestTest,
    tag_filter: &BTreeSet<String>,
) -> bool {
    test.tags
        .iter()
        .any(|tag| DEFAULT_EXCLUDED_WPT_TAGS.contains(&tag.as_str()) && tag_filter.contains(tag))
}

fn parse_case_filter_from_env() -> Result<BTreeSet<String>> {
    match std::env::var("MOLI_WPT_CASE") {
        Ok(value) => parse_case_filter(&value),
        Err(std::env::VarError::NotPresent) => Ok(BTreeSet::new()),
        Err(error) => Err(anyhow!("failed to read MOLI_WPT_CASE: {error}")),
    }
}

fn parse_tag_filter_from_env() -> Result<BTreeSet<String>> {
    match std::env::var("MOLI_WPT_TAG") {
        Ok(value) => parse_tag_filter(&value),
        Err(std::env::VarError::NotPresent) => Ok(BTreeSet::new()),
        Err(error) => Err(anyhow!("failed to read MOLI_WPT_TAG: {error}")),
    }
}

fn default_status() -> String {
    "pass".to_owned()
}

fn default_wait_until() -> String {
    "load".to_owned()
}

fn default_timeout_ms() -> u64 {
    5000
}

pub fn load_all_manifest_including_excluded() -> Result<Vec<WptManifestTest>> {
    let scope = WptManifestScope::from_env()?;
    let tag_filter = parse_tag_filter_from_env()?;
    let case_filter = parse_case_filter_from_env()?;
    let selected = parse_manifest(raw_manifest_str()?)?
        .into_iter()
        .filter(|test| scope.includes(test.suite))
        .filter(|test| case_filter.is_empty() || case_filter.contains(&test.id))
        .filter(|test| {
            tag_filter.is_empty() || test.tags.iter().any(|tag| tag_filter.contains(tag))
        })
        .collect::<Vec<_>>();
    if selected.is_empty() {
        return Err(anyhow!("WPT manifest selection produced no tests"));
    }
    Ok(selected)
}
