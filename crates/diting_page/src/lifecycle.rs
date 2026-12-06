#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleState {
    Idle,
    Loading,
    DomContentLoaded,
    Loaded,
    NetworkIdle,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitUntil {
    Load,
    DomContentLoaded,
    /// Puppeteer's `networkidle0` / `networkidle2`: navigate_single keeps a
    /// 500ms quiet-window wait with the matching in-flight threshold for
    /// these.
    NetworkIdle0,
    NetworkIdle2,
    /// Post-load DOM & network quiescence window (`Page::wait_dom_stable`).
    DomStable,
    /// Full document readiness including post-load SPA/async content settle.
    Done,
}

impl WaitUntil {
    /// Parse a puppeteer/playwright/fetch `waitUntil` string. Unrecognized
    /// values fall back to `load`, matching Playwright's tolerance.
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "domcontentloaded" => WaitUntil::DomContentLoaded,
            "networkidle0" | "networkidle" => WaitUntil::NetworkIdle0,
            "networkidle2" => WaitUntil::NetworkIdle2,
            "domstable" => WaitUntil::DomStable,
            "done" => WaitUntil::Done,
            _ => WaitUntil::Load,
        }
    }
}
