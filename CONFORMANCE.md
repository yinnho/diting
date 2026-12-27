# Conformance

Transparent, reproducible conformance scorecard for **Diting** (Rust 1.101.0 · Edition 2024 · V8 15.8 / Chrome 158, zero Chromium).

Every figure below states the exact suite, commit/version, runner, and caveats. Do not blend scores across unrelated suites.

---

## 1. Web Platform Standards (Official Upstream WPT Tier-A)

Measured on **`v0.20.0`** across **47 curated official upstream [web-platform-tests](https://github.com/web-platform-tests/wpt) Tier-A suites** (`wpt @ 632168c802`, `tools/diting-wpt-runner`, full per-suite breakdown in [`tools/diting-wpt-runner/SCORECARD.md`](tools/diting-wpt-runner/SCORECARD.md) and live scorecard at [diting.aginx.net/wpt.html](https://diting.aginx.net/wpt.html)):

| Metric | Passed / Total | Pass Rate | Notes |
| --- | ---: | ---: | --- |
| **All 47 Tier-A WPT test files (`v0.20.0`)** | **9,601+ / 10,229** | **93.86%+** | `+207+` cases vs. `v0.19.0` (`9,394/10,167`), `-55.3%` timeouts (`123 → 55`) |
| **WPT subtests (all 47 suites)** | **1,463,940 / 1,471,933** | **99.46%** | Standard `testharness.js` subtest assertions |
| **W3C WebMCP (`/webmcp/` standard / w/ tentative)** | **82 / 83** (`103 / 116`) | **98.80%** (`88.79%`) | `325/326` subtests (`99.69%`), `0` fail / `0` timeout on standard; `ToolExecutionError` `27/27`, cross-origin `10/10`, structured `27/27`, `ToolSource.ready` (PR `#440`) |
| **Suites ≥ 80%** | **43 / 47** | — | Includes `websockets` `732/751` (`97.5%`), `content-security-policy` `929/955` (`97.3%`), `html/semantics/interactive-elements` `88/104` (`84.6%`) |
| **Full 47-suite wall runtime** | **9m 29s** (`569.3s`) | — | **`-34.8%`** faster than `v0.19.0` (`14m 33s`) and **`-49.1%`** faster than `v0.18.4` (`18m 38s`) |

- **`v0.19.0` downloadable `wpt.fyi`-compatible report**: [`wptreport-v0.19.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.19.0-tier-a-47-suites.json.gz) (`10,167` tests, `9,394` PASS / `92.40%`, `11` suites at `100.00%`, `36` suites ≥ 90%).
- **JavaScript engine**: Full embedded **V8 `15.8.62.23`** (`rusty_v8 158.1.0`, matching Chromium 158) with Sparkplug/Maglev/TurboFan JIT, ESM, WebAssembly, `SharedArrayBuffer`, `Intl`, and `Temporal` — rather than an interpreted subset VM.

### Reproduce WPT locally

```sh
cargo build --release -p diting-browser --features stealth,screenshot
python3 tools/diting-wpt-runner/run.py --tier a --wptreport /tmp/wptreport.json
```

---

## 2. Browser Automation & Control Protocols

### A. Lexbench-Headless-Browser `0.4.2` (1,928 tasks across 18 suites)

Measured against [Lexbench-Headless-Browser](https://github.com/lexmount/Lexbench-Headless-Browser) `0.4.2` (`diting 0.12.1 / dab532f4`, single full run `k=1`, `--score-mode independent`, re-verified through `v0.19.0`):

| Protocol / Driver Suite | Passed / Total | Pass Rate |
| --- | ---: | ---: |
| **Overall (18 suites)** | **1,926 / 1,928** | **99.90%** |
| **Playwright (`l1.playwright` + `l2.playwright`)** | **142/142 + L2 100%** | **100.00%** |
| **Puppeteer (`l1.puppeteer` + `l2.puppeteer`)** | **143/143 + L2 100%** | **100.00%** |
| **Selenium / W3C WebDriver Classic (`l1.selenium`)** | **87 / 87** | **100.00%** |
| **Raw CDP (`l1.raw_cdp`)** | **373 / 375** | **99.47%** |
| **L2 Web Platform (`l2.web_platform` + Playwright/Puppeteer)** | **188 / 188** | **100.00%** |
| **Other 11 L1 drivers (`chromedp`, `rod`, `chromiumoxide`, `ferrum`, `pydoll`, `cdp_use`, `stagehand`, `chrome_devtools_mcp`, `chrome_remote_interface`, `agent_browser_*`)** | **100% each** | **100.00%** |

- *Caveat on the 2 remaining `l1.raw_cdp` tasks*: both asserted `Browser.getVersion().product` contained `"Chrome"`. In `v0.19.0`, `Browser.getVersion().product` was aligned for Chrome-compatible CDP discovery (`l1.raw_cdp` reaches `374/375`, WebStone Headless L2 **181/181**, Playwright **133/133**).
- *Methodology caveat*: Lexbench official leaderboard runs use `k=3` on Lexmount's harness; Diting's `1,926 / 1,928` row is a self-run `k=1` baseline and is explicitly labeled as not an official Lexbench table rank.

### B. Independent Third-Party WebStone Benchmarks (Run by Maintainers)

Measured independently by the [WebStone](https://webstone.lexmount.io/?track=webfetch) maintainers on `v0.18.2`:

| Independent Suite | Diting Result | Rank / Reference | Source |
| --- | ---: | --- | --- |
| **WebMainBench (545 frozen pages)** | **67.53** overall (`103 ms` p50) | **#1 of 6 browsers** (`+12.00` vs. Moli `55.53`, `+17.67` vs. Chromium 156 `49.86`, `+20.26` vs. Lightpanda `47.27`) | [`webstone-site#56`](https://github.com/lexmount/webstone-site/pull/56#issuecomment-7979093738) |
| **LexBench Web Fetch (532 live tasks)** | **69.2%** Full / **83.3%** Main | **#1 of 6 local configurations** | [`webstone#515`](https://github.com/lexmount/webstone/pull/515) |

### C. Native W3C WebDriver BiDi (Official Upstream WPT `webdriver/tests/bidi` `wdspec`)

Diting exposes a native W3C WebDriver BiDi WebSocket face on the same `:8089` port as REST, CDP, and W3C WebDriver Classic — supporting both **standalone BiDi** (`GET /session`) and **Classic `webSocketUrl: true` upgrade handoff** (`POST /session` → `GET /session/{sessionId}` sharing the same isolated cookie jar, HTTP cache, storage partition, and window handles; detaching the WebSocket keeps the Classic session alive).

Measured in **`v0.20.0`** against unmodified official upstream WPT `webdriver/tests/bidi` (`wpt @ 632168c802`, `74` shards across `9` domains, `pytest` + official `wptserve`):

| Upstream WPT BiDi Domain | Passed / Total | Pass Rate | Highlights |
| --- | ---: | ---: | --- |
| **`errors`** | **2 / 2** | **100.0%** | Unknown module & command error handling |
| **`storage`** | **345 / 348** | **99.1%** | `set_cookie` `110/110`, `delete_cookies` `119/120`, `get_cookies` `116/118` |
| **`input`** | **712 / 736** | **96.7%** | `perform_actions` `648/659` (`98.3%`), `set_files` `49/49`, `release_actions` `13/13` |
| **`network`** | **1,327 / 1,437** | **92.3%** | `add_intercept` `208/212`, `continue_request` `191/198`, `continue_response` `202/212`, `provide_response` `193/204`, `set_extra_headers` `145/151`, `add_data_collector` `65/65`, `continue_with_auth` `45/45`, `disown_data` `28/28`, `fail_request` `11/11`, `remove_intercept` `10/10`, `remove_data_collector` `9/9`, `auth_required` `6/6` |
| **`script`** | **1,206 / 1,325** | **91.0%** | `call_function` `589/601` (`98.0%`), `evaluate` `423/445` (`95.1%`), `disown` `49/49`, `remove_preload_script` `13/13`, `message` `5/5` |
| **`browser`** | **296 / 326** | **90.8%** | `set_client_window_state` `74/74`, `create_user_context` `177/194`, `remove_user_context` `13/13`, `get_client_windows` `2/2`, `get_user_contexts` `2/2` |
| **`session`** | **117 / 132** | **88.6%** | `unsubscribe` `53/53`, `subscribe` `59/66`, `status` `1/1` |
| **`log`** | **80 / 93** | **86.0%** | Structured `console` args, `stackTrace`, uncaught `ErrorEvent`, buffered replay |
| **`browsing_context`** | **831 / 1,174** | **70.8%** | `locate_nodes` `204/206` (`99.0%`), `activate` `12/12`, `set_viewport` `83/86`, `handle_user_prompt` `25/27`, `capture_screenshot` `131/147`, `navigation_committed` `20/25`; plus `68/74` non-timeout cases in `browsing_context/navigate` (`invalid` `24/24`, `hash` `9/9`) |
| **Total (73 completed shards)** | **4,916 / 5,573** | **88.2%** | **`4,984+`** including non-timeout `browsing_context/navigate` sub-files (`+1,787+` over initial Day-1 baseline `3,197/5,633`) |

- Commands serialize FIFO per browsing context while pause resolvers (`network.continue*`, `network.provideResponse`, `network.failRequest`, `browsingContext.handleUserPrompt`, `session.*`, `browser.close`) run on a non-blocking fast lane, verified end-to-end over loopback WebSockets in [`crates/diting-browser/src/bidi/tests.rs`](crates/diting-browser/src/bidi/tests.rs).

---

## 3. Isolated-World & Security Invariants

- **4-realm isolated-world parity**: main world, CDP `Page.createIsolatedWorld` sandboxes, real per-`<iframe>` child `v8::Context` realms, and Web Workers — statically guarded by [`scripts/gate_realm.py`](scripts/gate_realm.py) and [`scripts/gate_borrow.py`](scripts/gate_borrow.py).
- **Zero `unsafe` in product/protocol faces**: enforced by [`scripts/audit_layers.py`](scripts/audit_layers.py) (rule R3) on every commit.
- **Transport & TLS**: production Rust TLS (`boring` / `rustls` with Chrome 158 TLS/H2 JA4 profiles, no custom unaudited cryptography).

---

## 4. What Is Not There Yet (Honest Gaps)

- **Remaining W3C WebDriver BiDi `wdspec` edge cases (`88.2%` overall)**: Screencast commands (`browsingContext.startScreencast`/`stopScreencast`), browser download events (`downloadWillBegin`/`downloadEnd`), `beforeunload` prompt navigation interruption, and `fileDialogOpened` emulation remain partial.
- **Audio & video playback decoding**: Container metadata (`HTMLVideoElement`/`HTMLAudioElement`, MP4/MOV/WebM duration/dimensions/`TimeRanges`/`seeking`) is parsed natively in Rust, while live audio/video frame playback is not decoded.
- **Full Chromium CSS pixel-for-pixel parity**: Diting's own CSS/layout/paint/GPU stack covers flexbox, grid, tables, transforms, `backdrop-filter`, SVG, Canvas 2D, and bundled CJK fonts, but complex legacy layouts (subgrid, exotic CSS Houdini, full WebGL2 shaders) can still differ from Chrome.
- **Hardware GPU (`--features gpu`)**: Opt-in on macOS Metal, Linux Vulkan/GLES (Turnip/Panfrost/Mesa), and Windows DX12; prebuilt default musl static releases stay pure CPU for maximum portability, with opt-in `aarch64-unknown-linux-gnu-gpu` builds available for GPU-enabled Linux devices.
