# Conformance

Transparent, reproducible conformance scorecard for **Diting** (Rust 1.101.0 · Edition 2024 · V8 15.8 / Chrome 158, zero Chromium).

Every figure below states the exact suite, commit/version, runner, and caveats. Do not blend scores across unrelated suites.

---

## 1. Web Platform Standards (Official Upstream WPT Tier-A)

Measured on **`v0.21.0`** (`4a99d7f8`) across **47 curated official upstream [web-platform-tests](https://github.com/web-platform-tests/wpt) Tier-A suites** (`wpt @ 632168c802`, `tools/diting-wpt-runner`, full per-suite breakdown in [`tools/diting-wpt-runner/SCORECARD.md`](tools/diting-wpt-runner/SCORECARD.md) and live scorecard at [diting.aginx.net/wpt.html](https://diting.aginx.net/wpt.html)):

| Metric | Passed / Total | Pass Rate | Notes |
| --- | ---: | ---: | --- |
| **All 47 Tier-A WPT test files (`v0.21.0`, unadjusted)** | **9,670 / 10,229** | **94.54%** | **`+69`** cases vs. `v0.20.0` (`9,601/10,229` = `93.86%`), **`+276`** vs. `v0.19.0` (`9,394/10,167`); `html/dom` `+15`, `domparsing` `+14`, `dom` `+11`, `forms` `+10`, `interactive-elements` `+7`, `CSP` `+4`, `fetch/api` `+4`, `resource-timing` `+4`, `encoding` `+1` |
| **WPT subtests (all 47 suites)** | **1,465,714 / 1,471,904** | **99.58%** | Standard `testharness.js` subtest assertions |
| **Non-`encoding` 46 suites** | **8,366 / 8,916** | **93.83%** | `314,081 / 320,062` subtests (**`98.13%`**), `+68` cases vs. `v0.20.0` (`93.07%`) |
| **W3C WebMCP (`/webmcp/` standard / w/ tentative)** | **82 / 83** (`103 / 116`) | **98.80%** (`88.79%`) | `325/326` subtests (`99.69%`), `0` fail / `0` timeout on standard; `ToolExecutionError` `27/27`, cross-origin `10/10`, structured `27/27`, `ToolSource.ready` (PR `#440`) |
| **Tier coverage (`100%` / `≥ 90%` / `≥ 80%`)** | **9\* / 36 / 43 of 47** | — | \*Unadjusted single run (`compression` hit 1 transient `wptserve` timeout [`37/38`] and passes `38/38` on isolated recheck; unadjusted `9,670/10,229` reported verbatim). Includes `content-security-policy` `933/955` (`97.7%`), `websockets` `732/751` (`97.5%`), `fetch/api` `322/333` (`96.7%`), `resource-timing` `158/169` (`93.5%`), `dom` `742/832` (`89.2%`), `interactive-elements` `91/104` (`87.5%`), `forms` `441/524` (`84.2%`), `domparsing` `76/99` (`76.8%`, `93.1%` subtests), `html/dom` `180/262` (`68.7%`) |
| **Full 47-suite wall runtime** | **9m 48s** (`588.21s`) | — | Single unadjusted run at `--jobs 8 --recycle-every 80` (0 retries, 0 skipped, 0 custom exclusions) |

- **`v0.21.0` downloadable `wpt.fyi`-compatible report**: [`wptreport-v0.21.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.21.0-tier-a-47-suites.json.gz) (`11 MB` gzipped, SHA-256 `7e0950232dd3ef290e50dc06218c22b161d32be2a1d1c417399f79b9944d5579`; `10,229` tests, `9,670` PASS / `94.54%`, `1,465,714 / 1,471,904` subtests `99.58%`, `9` suites at `100.00%` unadjusted, `36` suites ≥ 90%, `43` suites ≥ 80%).
- **JavaScript engine**: Full embedded **V8 `15.8.62.23`** (`rusty_v8 158.1.0`, matching Chromium 158) with Sparkplug/Maglev/TurboFan JIT, ESM, WebAssembly, `SharedArrayBuffer`, `Intl`, and `Temporal` — rather than an interpreted subset VM.

### Reproduce WPT locally

```sh
cargo build --release -p diting-browser --features stealth,screenshot
cargo build --release --manifest-path tools/diting-wpt-runner/Cargo.toml
./tools/diting-wpt-runner/checkout_upstream_wpt.sh /tmp/wpt_upstream
DITING_NO_PLUGINS=1 tools/diting-wpt-runner/target/release/diting-wpt-runner \
  --binary ./target/release/diting --upstream-wpt /tmp/wpt_upstream \
  --jobs 8 --recycle-every 80 --wptreport /tmp/wptreport.json --out /tmp/wpt_out
```

---

## 2. Browser Automation, Extraction & Performance Benchmarks

### A. Lexbench-Headless-Browser `0.4.2` (1,928 tasks across 18 suites)

Measured against [Lexbench-Headless-Browser](https://github.com/lexmount/Lexbench-Headless-Browser) `0.4.2` (`diting 0.12.1 / dab532f4`, single full run `k=1`, `--score-mode independent`, re-verified through `v0.19.0`–`v0.20.0`):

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

### B. Independent Third-Party WebStone Benchmarks (Run by Maintainers on `v0.18.2`) & `v0.21.0` Self-Runs

**Independent third-party runs** measured by the [WebStone](https://webstone.lexmount.io/?track=webfetch) maintainers on `v0.18.2`:

| Independent Suite (Maintainer-Run on `v0.18.2`) | Diting Result | Rank / Reference | Source |
| --- | ---: | --- | --- |
| **WebMainBench (545 frozen pages)** | **67.53** overall (`103 ms` p50) | **#1 of 6 browsers** (`+12.00` vs. Moli `55.53`, `+17.67` vs. Chromium 156 `49.86`, `+20.26` vs. Lightpanda `47.27`) | [`webstone-site#56`](https://github.com/lexmount/webstone-site/pull/56#issuecomment-7979093738) |
| **LexBench Web Fetch (532 live tasks)** | **69.2%** Full / **83.3%** Main | **#1 of 6 local configurations** | [`webstone#515`](https://github.com/lexmount/webstone/pull/515) |

**`v0.21.0` local self-runs** (distinct from the independent maintainer runs above; not an official third-party leaderboard submission):

| `v0.21.0` Self-Run Benchmark | Result | Breakdown / Comparison |
| --- | ---: | --- |
| **WebMainBench 545-Page Live Browser + Official Scorer** (`use_llm=false`) | **545 / 545 (100.0% OK) · 75.28 overall** | **`+7.75`** vs. independent WebStone `v0.18.2` (`67.53`); **`+19.75`** above #2 Moli (`55.53`). Metrics: `text_edit` **`71.85`**, `code_edit` **`91.94`**, `table_edit` **`70.70`**, `table_TEDS` **`54.11`**, `formula_edit` **`87.82`**; latency p50 **`103.5 ms`** / mean **`337.7 ms`** |
| **Speedometer 3.1** (3 iterations, Apple Silicon macOS) | **Score 2.49 · Peak RSS 747.8 MB** | **`+70.5%`** score vs. `v0.20.0` (`1.46`, `83.64s → 48.09s`), **`-60.0%`** Peak RSS vs. `v0.20.0` (`1,868.9 MB`, less than half of headless Chrome's `1,548.3 MB`); `Editor-CodeMirror` **`10.05×`** faster (`1,142.8 ms → 113.7 ms`), `Perf-Dashboard` **`4.57×`** faster (`3,956.5 ms → 866.6 ms`) |

### C. Native W3C WebDriver BiDi (Official Upstream WPT `webdriver/tests/bidi` `wdspec`)

Diting exposes a native W3C WebDriver BiDi WebSocket face on the same `:8089` port as REST, CDP, and W3C WebDriver Classic — supporting both **standalone BiDi** (`GET /session`) and **Classic `webSocketUrl: true` upgrade handoff** (`POST /session` → `GET /session/{sessionId}` sharing the same isolated cookie jar, HTTP cache, storage partition, and window handles; detaching the WebSocket keeps the Classic session alive).

Measured in **`v0.21.0`** (`4a99d7f8`) against unmodified official upstream WPT `webdriver/tests/bidi` (`wpt @ 632168c802`, **`74/74` shards completed, `0` errors, `0` shard timeouts, `194.9s`**, `pytest` + official `wptserve`):

| Upstream WPT BiDi Domain | Passed / Total | Pass Rate | Highlights |
| --- | ---: | ---: | --- |
| **`errors`** | **2 / 2** | **100.0%** | Unknown module & command error handling |
| **`input`** | **735 / 736** | **99.9%** | `perform_actions` `659/659` (`100%`), `set_files` `49/49`, `release_actions` `13/13`, `file_dialog_opened` `14/15` |
| **`browser`** | **312 / 314** | **99.4%** | `set_download_behavior` `41/41` (`100%`), `set_client_window_state` `74/74`, `create_user_context` `180/182`, `remove_user_context` `13/13`, `get_client_windows` `2/2`, `get_user_contexts` `2/2` |
| **`storage`** | **345 / 348** | **99.1%** | `set_cookie` `110/110`, `delete_cookies` `119/120`, `get_cookies` `116/118` |
| **`log`** | **89 / 93** | **95.7%** | Structured `console` args, `stackTrace`, uncaught `ErrorEvent`, buffered replay |
| **`network`** | **1,351 / 1,437** | **94.0%** | `continue_response` `212/212`, `provide_response` `203/204`, `add_intercept` `208/212`, `continue_request` `194/198`, `set_extra_headers` `145/151`, `add_data_collector` `65/65`, `continue_with_auth` `45/45`, `disown_data` `28/28`, `fail_request` `11/11`, `remove_intercept` `10/10`, `remove_data_collector` `9/9`, `auth_required` `6/6` |
| **`script`** | **1,244 / 1,325** | **93.9%** | `call_function` `595/601` (`99.0%`), `evaluate` `424/445` (`95.3%`), `disown` `49/49`, `remove_preload_script` `13/13`, `message` `5/5` |
| **`session`** | **119 / 132** | **90.2%** | `unsubscribe` `53/53`, `subscribe` `61/66`, `status` `1/1` |
| **`browsing_context`** | **1,081 / 1,287** | **84.0%** | `locate_nodes` `205/206` (`99.5%`), `handle_user_prompt` `27/27`, `close` `19/19`, `history_updated` `15/15`, `user_prompt_closed` `14/14`, `activate` `12/12`, `download_will_begin` `8/8`, `stop_screencast` `7/7`, `start_screencast` `52/54`, `set_viewport` `85/86`, `user_prompt_opened` `19/20`, `navigation_committed` `24/25`, `navigation_started` `27/29`, `navigation_failed` `12/14`, `download_end` `11/12`, `capture_screenshot` `138/147`, `navigate` `91/121` |
| **Total (`74/74` shards)** | **5,278 / 5,674** | **93.0%** | **`+4.8 pp`** vs. `v0.20.0` (`88.2%`), **`0` errors, `0` shard timeouts, `194.9s`** (`+2,081` over Day-1 baseline `3,197/5,633`) |

- Commands serialize FIFO per browsing context while pause resolvers (`network.continue*`, `network.provideResponse`, `network.failRequest`, `browsingContext.handleUserPrompt`, `session.*`, `browser.close`) run on a non-blocking fast lane, verified end-to-end over loopback WebSockets in [`crates/diting-browser/src/bidi/tests.rs`](crates/diting-browser/src/bidi/tests.rs).

### D. `wpt.fyi` Reference Context (Aligned Stable Chrome 159 / Firefox 162 / Safari 27.3)

For transparent context against shipping desktop browsers, below is an exact path-for-path query of the latest aligned **`wpt.fyi` stable** runs (`rev 378208ebc4`, `2026-12-18`: Chrome `159.0.8154.112` run `5894267609022464`, Firefox `162.0.1` run `6233913085919232`, Safari `27.3` run `5932233467363328`) alongside Diting `v0.21.0` (local `wptserve` on `rev 632168c802`):

| W3C WebDriver BiDi Domain (`/webdriver/tests/bidi/*`) | Diting `0.21.0` | Chrome `159` Stable | Firefox `162` Stable | Safari `27.3` Stable |
| --- | ---: | ---: | ---: | ---: |
| **`errors`** | **2 / 2 (100.0%)** | 2 / 2 (100.0%) | 2 / 2 (100.0%) | 0 / 2 (0.0%) |
| **`input`** | **735 / 736 (99.9%)** | 720 / 731 (98.5%) | 717 / 731 (98.1%) | 0 / 328 (0.0%) |
| **`browser`** | **312 / 314 (99.4%)** | 279 / 312 (89.4%) | 222 / 288 (77.1%) | 0 / 180 (0.0%) |
| **`storage`** | **345 / 348 (99.1%)** | 348 / 348 (100.0%) | 347 / 348 (99.7%) | 0 / 99 (0.0%) |
| **`log`** | **89 / 93 (95.7%)** | 91 / 93 (97.8%) | 83 / 93 (89.2%) | 0 / 93 (0.0%) |
| **`network`** | **1,351 / 1,437 (94.0%)** | 1,364 / 1,430 (95.4%) | 1,424 / 1,435 (99.2%) | 0 / 1,173 (0.0%) |
| **`script`** | **1,244 / 1,325 (93.9%)** | 1,143 / 1,158 (98.7%) | 1,143 / 1,155 (99.0%) | 0 / 772 (0.0%) |
| **`session`** | **119 / 132 (90.2%)** | 132 / 132 (100.0%) | 131 / 132 (99.2%) | 0 / 132 (0.0%) |
| **`browsing_context`** | **1,081 / 1,287 (84.0%)** | 1,147 / 1,238 (92.6%) | 1,151 / 1,277 (90.1%) | 0 / 869 (0.0%) |
| **BiDi Total (9 domains)** | **5,278 / 5,674 (93.0%)** | **5,226 / 5,444 (96.0%)** | **5,220 / 5,461 (95.6%)** | **0 / 3,648 (0.0%)** |

- **47 Tier-A WPT suites path-for-path reference** (`10,198` overlapping paths on `wpt.fyi` stable rev `378208ebc4`): Diting `0.21.0` `9,670 / 10,229` (`94.54%`, `99.58%` subtests) vs. Chrome `159` Stable `8,887 / 10,198` (`87.14%`, `98.56%` subtests), Firefox `162` Stable `8,505 / 10,198` (`83.40%`, `97.90%` subtests), Safari `27.3` Stable `8,160 / 10,198` (`80.02%`, `97.63%` subtests).
- *Mandatory methodology disclosure*: Do **not** read the 47-suite Tier-A aggregate as claiming Diting exceeds Chrome on general browser compatibility. Diting's higher aggregate on this curated 47-suite slice reflects (1) shipping draft/modern specs not yet enabled by default in Chrome 159 Stable (`webmcp` `98.8%` vs `1.2%`, `WebCryptoAPI` Modern Algorithms `100%` vs `56.5%`, `compression` brotli `97.4%` vs `26.3%`) and (2) `wpt.fyi` CI skips (`184` skipped tests on Chrome, mainly `websockets` HTTP/3 variants). On core mature HTML/DOM suites, Chrome 159 Stable still leads Diting (e.g., `html/dom` `84.7%` vs `68.7%`, `domparsing` `84.7%` vs `76.8%`, `html/semantics/forms` `91.2%` vs `84.2%`, `html/semantics/scripting-1` `93.9%` vs `87.4%`, `performance-timeline` `96.9%` vs `81.2%`).

---

## 3. Isolated-World, Security & Dependency Hygiene Invariants

- **4-realm isolated-world parity**: main world, CDP `Page.createIsolatedWorld` sandboxes, real per-`<iframe>` child `v8::Context` realms, and Web Workers — statically guarded by [`scripts/gate_realm.py`](scripts/gate_realm.py) and [`scripts/gate_borrow.py`](scripts/gate_borrow.py).
- **Zero `unsafe` in product/protocol faces**: enforced by [`scripts/audit_layers.py`](scripts/audit_layers.py) (rule R3) on every commit.
- **Minimal, duplicate-free dependency tree (`v0.21.0`)**: **`-30`** external packages removed from `Cargo.lock` (`488 → 458`), **`0`** runtime multi-version duplicate crates in the default `stealth,screenshot` release binary, 100% `deno_*`-free (`deno_error` retired), `axum 0.8` with native ~100-line RFC 6455 WS upgrade on `tokio-tungstenite 0.30`, and `diting_urlpattern` migrated off `unic-ucd-ident` to ICU4X `icu_properties 2.4`.
- **Transport & TLS**: production Rust TLS (`boring` / `rustls` with Chrome 158 TLS/H2 JA4 profiles, no custom unaudited cryptography).

---

## 4. What Is Not There Yet (Honest Gaps)

- **Remaining `7.0%` (`396 / 5,674`) W3C WebDriver BiDi `wdspec` edge cases (`93.0%` overall)**: While screencast (`start_screencast` `52/54`, `stop_screencast` `7/7`), downloads (`set_download_behavior` `41/41`, `download_will_begin` `8/8`, `download_end` `11/12`), `file_dialog_opened` (`14/15`), and `beforeunload`/user-prompt handling (`handle_user_prompt` `27/27`, `user_prompt_closed` `14/14`, `user_prompt_opened` `19/20`) now pass in `v0.21.0`, remaining BiDi gaps concentrate in `browsingContext.print` PDF page-range/scale options (`88/137`), multi-frame `contextCreated`/`getTree` lifecycle ordering (`28/67`, `27/45`), complex `navigate`/`reload`/`traverseHistory` cross-origin edge cases (`91/121`, `29/42`, `23/38`), `network` cached/redirect event metadata (`response_started` `51/69`, `response_completed` `52/69`), and worker/sandbox `script.realmCreated`/`addPreloadScript` edge cases.
- **Audio & video playback decoding**: Container metadata (`HTMLVideoElement`/`HTMLAudioElement`, MP4/MOV/WebM duration/dimensions/`TimeRanges`/`seeking`) is parsed natively in Rust, while live audio/video frame playback is not decoded.
- **Full Chromium CSS pixel-for-pixel parity**: Diting's own CSS/layout/paint/GPU stack covers flexbox, grid, tables, transforms, `backdrop-filter`, SVG, Canvas 2D, and bundled CJK fonts, but complex legacy layouts (subgrid, exotic CSS Houdini, full WebGL2 shaders) can still differ from Chrome.
- **Hardware GPU (`--features gpu`)**: Opt-in on macOS Metal, Linux Vulkan/GLES (Turnip/Panfrost/Mesa), and Windows DX12; prebuilt default musl static releases stay pure CPU for maximum portability, with opt-in `aarch64-unknown-linux-gnu-gpu` builds available for GPU-enabled Linux devices.
