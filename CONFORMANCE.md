# Conformance

Transparent, reproducible conformance scorecard for **Diting** (Rust 1.101.0 · Edition 2024 · V8 15.8 / Chrome 158, zero Chromium).

Every figure below states the exact suite, commit/version, runner, and caveats. Do not blend scores across unrelated suites.

---

## 1. Web Platform Standards (Official Upstream WPT Tier-A)

Measured on **`v0.19.0`** across **47 curated official upstream [web-platform-tests](https://github.com/web-platform-tests/wpt) Tier-A suites** (`tools/diting-wpt-runner`, full per-suite breakdown in [`tools/diting-wpt-runner/SCORECARD.md`](tools/diting-wpt-runner/SCORECARD.md) and live scorecard at [diting.aginx.net/wpt.html](https://diting.aginx.net/wpt.html)):

| Metric | Passed / Total | Pass Rate | Notes |
| --- | ---: | ---: | --- |
| **All 47 Tier-A WPT test files** | **9,394 / 10,167** | **92.40%** | `+445` vs. `v0.18.4`, `0` regressions |
| **Non-`encoding` 46 suites** | **8,747 / 9,574** | **91.36%** | Excludes large legacy charset tables |
| **WPT subtests (all 47 suites)** | **1,500,000+ / ~1.51M** | **99.43%** | Standard `testharness.js` subtest assertions |
| **Suites at 100.00%** | **11 / 47** | — | Includes `workers` (`236/236`), `cors` (`25/25`), `url` (`79/79`), `compression` (`38/38`), `fetch/data-urls` (`5/5`) |
| **Suites ≥ 90%** | **36 / 47** | — | `41 / 47` at ≥ 80% |
| **Full 47-suite wall runtime** | **14m 33s** (`872.8s`) | — | `-21.9%` faster than `v0.18.4` (`18m 38s`) |

- **Current `main` progress (`wpt @ 632168c802`, `10,229` executable cases)**: **`9,601 / 10,229` (`93.86%`)** in **`9m 29s` (`569.3s`, `-34.8%` vs. `v0.19.0`)**, with **`99.46%` subtests** (`1,463,940 / 1,471,933`) and **`43 / 47`** suites at ≥ 80% — including **`/webmcp/` at `82 / 83` (`98.80%`, `0` failures, `0` timeouts; only 1 optional BFCache `PRECONDITION_FAILED`)**, **`websockets` at `732 / 751` (`97.5%`)**, **`content-security-policy` at `929 / 955` (`97.3%`)**, and **`html/semantics/interactive-elements` at `88 / 104` (`84.6%`, verified post-fix)**.
- **Downloadable `wpt.fyi`-compatible report**: [`wptreport-v0.19.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.19.0-tier-a-47-suites.json.gz) (`10,167` tests).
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

### C. Native W3C WebDriver BiDi

Diting exposes a native W3C WebDriver BiDi WebSocket face on the same `:8089` port as REST, CDP, and W3C WebDriver Classic — supporting both **standalone BiDi** (`GET /session`) and **Classic `webSocketUrl: true` upgrade handoff** (`POST /session` → `GET /session/{sessionId}` sharing the same isolated cookie jar, HTTP cache, storage partition, and window handles; detaching the WebSocket keeps the Classic session alive):

| BiDi Domain | Implemented Surface |
| --- | --- |
| **`session`** | `status`, `new`, `end`, `subscribe`, `unsubscribe` |
| **`browser`** | `getUserContexts`, `createUserContext`, `removeUserContext`, `close` |
| **`browsingContext`** | `activate`, `captureScreenshot`, `close`, `create`, `getTree`, `handleUserPrompt`, `locateNodes` (`css`, `xpath`, `innerText`, `context`, `accessibility`), `navigate`, `print`, `reload`, `setViewport`, `traverseHistory`, plus lifecycle & user-prompt events |
| **`script`** | `evaluate`, `callFunction` (`sharedId`, `handle`, `ChannelValue`), `getRealms`, `addPreloadScript`, `removePreloadScript`, `disown`, plus `script.message` and realm lifecycle events |
| **`log`** | `log.entryAdded` (console & uncaught JS exceptions) |
| **`network`** | `addIntercept`, `removeIntercept`, `continueRequest`, `continueResponse`, `provideResponse`, `failRequest`, `continueWithAuth`, `setCacheBehavior`, plus `beforeRequestSent`, `responseStarted`, `responseCompleted`, `authRequired`, `fetchError` events |
| **`storage`** | `getCookies`, `setCookie`, `deleteCookies` across `context` and `storageKey` partitions |
| **`input`** | `performActions` (`key`, `pointer`, `wheel`, `pause` with W3C PUA keys & element origins), `releaseActions`, `setFiles`, plus `input.fileDialogOpened` |

- Commands serialize FIFO per browsing context while pause resolvers (`network.continue*`, `network.provideResponse`, `network.failRequest`, `browsingContext.handleUserPrompt`, `session.*`, `browser.close`) run on a non-blocking fast lane, verified end-to-end over loopback WebSockets in [`crates/diting-browser/src/bidi/tests.rs`](crates/diting-browser/src/bidi/tests.rs).

---

## 3. Isolated-World & Security Invariants

- **4-realm isolated-world parity**: main world, CDP `Page.createIsolatedWorld` sandboxes, real per-`<iframe>` child `v8::Context` realms, and Web Workers — statically guarded by [`scripts/gate_realm.py`](scripts/gate_realm.py) and [`scripts/gate_borrow.py`](scripts/gate_borrow.py).
- **Zero `unsafe` in product/protocol faces**: enforced by [`scripts/audit_layers.py`](scripts/audit_layers.py) (rule R3) on every commit.
- **Transport & TLS**: production Rust TLS (`boring` / `rustls` with Chrome 158 TLS/H2 JA4 profiles, no custom unaudited cryptography).

---

## 4. What Is Not There Yet (Honest Gaps)

- **Upstream W3C WebDriver BiDi `wdspec` scoring**: Core native W3C WebDriver BiDi (all 8 domains above, standalone `GET /session` WebSocket, and Classic `webSocketUrl: true` upgrade handoff) is implemented and end-to-end contract-tested, while full upstream WPT `webdriver/tests/bidi` (`wdspec`) scoring is upcoming.
- **Audio & video playback decoding**: Container metadata (`HTMLVideoElement`/`HTMLAudioElement`, MP4/MOV/WebM duration/dimensions/`TimeRanges`/`seeking`) is parsed natively in Rust, while live audio/video frame playback is not decoded.
- **Full Chromium CSS pixel-for-pixel parity**: Diting's own CSS/layout/paint/GPU stack covers flexbox, grid, tables, transforms, `backdrop-filter`, SVG, Canvas 2D, and bundled CJK fonts, but complex legacy layouts (subgrid, exotic CSS Houdini, full WebGL2 shaders) can still differ from Chrome.
- **Hardware GPU (`--features gpu`)**: Opt-in on macOS Metal, Linux Vulkan/GLES (Turnip/Panfrost/Mesa), and Windows DX12; prebuilt default musl static releases stay pure CPU for maximum portability, with opt-in `aarch64-unknown-linux-gnu-gpu` builds available for GPU-enabled Linux devices.
