# Conformance

Transparent, reproducible conformance scorecard for **Diting** (Rust 1.101.0 · Edition 2024 · V8 15.8 / Chrome 158, zero Chromium).

Every figure below states the exact suite, commit/version, runner, and caveats. Do not blend scores across unrelated suites.

---

## 1. Web Platform Standards (Official Upstream WPT Tier-A)

Measured on **`v0.23.0`** (single full 47-suite unadjusted run on `a91288fb`) across **47 curated official upstream [web-platform-tests](https://github.com/web-platform-tests/wpt) Tier-A suites** (`wpt @ 632168c802`, `tools/diting-wpt-runner`, full per-suite breakdown in [`tools/diting-wpt-runner/SCORECARD.md`](tools/diting-wpt-runner/SCORECARD.md) and live scorecard at [diting.aginx.net/wpt.html](https://diting.aginx.net/wpt.html)):

| Metric | Passed / Total | Pass Rate | Notes |
| --- | ---: | ---: | --- |
| **All 47 Tier-A WPT test files (`v0.23.0`, unadjusted)** | **9,676 / 10,229** | **94.59%** | **`+5`** vs. `v0.22.0` (`9,671/10,229`), **`+6`** vs. `v0.21.0` (`9,670/10,229`), **`+75`** vs. `v0.20.0` (`9,601/10,229`), **`+282`** vs. `v0.19.0` (`9,394/10,167`); all 33 deterministic post-`v0.22.0` performance-wave regressions cleared + 7 new passes (`dom` `+4` to `745/832 = 89.5%`, `xhr` `+1` to `441/445 = 99.1%`, `encoding` `+1` to `1,305/1,313 = 99.4%`); `WebCryptoAPI` `338/338` (`100.0%`) on BoringSSL |
| **WPT subtests (all 47 suites)** | **1,465,754 / 1,471,932** | **99.58%** | Standard `testharness.js` subtest assertions |
| **Non-`encoding` 46 suites** | **8,371 / 8,916** | **93.89%** | `314,107 / 320,090` subtests (**`98.13%`**), `+4` vs. `v0.22.0` (`93.84%`), `+5` vs. `v0.21.0` (`93.83%`), `+73` vs. `v0.20.0` (`93.07%`) |
| **W3C WebMCP (`/webmcp/` standard / w/ tentative)** | **82 / 83** (`103 / 116`) | **98.80%** (`88.79%`) | `325/326` subtests (`99.69%`), `0` fail / `0` timeout on standard; `ToolExecutionError` `27/27`, cross-origin `10/10`, structured `27/27`, `ToolSource.ready` (PR `#440`) |
| **Tier coverage (`100%` / `≥ 90%` / `≥ 80%`)** | **10 / 36 / 43 of 47** | — | **10 suites at 100.0% unadjusted**: `WebCryptoAPI` (`338/338` on BoringSSL), `url` (`79/79`), `user-timing` (`59/59`), `compression` (`38/38`), `html/webappapis/timers` (`29/29`), `cors` (`25/25`), `urlpattern` (`11/11`), `fetch/data-urls` (`5/5`), `html/webappapis/structured-clone` (`3/3`), `html/webappapis/atob` (`2/2`). Plus `xhr` `441/445` (`99.1%`), `content-security-policy` `933/955` (`97.7%`), `websockets` `732/751` (`97.5%`), `fetch/api` `322/333` (`96.7%`), `resource-timing` `158/169` (`93.5%`), `dom` `745/832` (`89.5%`), `interactive-elements` `91/104` (`87.5%`), `forms` `441/524` (`84.2%`), `domparsing` `76/99` (`76.8%`, `93.1%` subtests), `html/dom` `180/262` (`68.7%`) |
| **Full 47-suite wall runtime** | **9m 16s** (`556.11s`) | — | Single unadjusted run at `--jobs 8 --recycle-every 80` (0 retries, 0 skipped, 0 custom exclusions; `-14s` faster than `v0.22.0`) |

- **`v0.23.0` `wpt.fyi`-compatible report**: `10,229` tests, `9,676` PASS (`94.59%`), `1,465,754 / 1,471,932` subtests (`99.58%`), `10` suites at `100.00%`, `36` suites ≥ 90%, `43` suites ≥ 80%, `9m16s`, SHA-256 `c8319c0dbe44c776ab308e9bb37712ce39ee97054889f07cf90f0abd6eb29bb9`. Archived `v0.22.0` downloadable report: [`wptreport-v0.22.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.22.0-tier-a-47-suites.json.gz) (SHA-256 `04211fc26685d2444d481d24d3dbfa16b08caaf6f0f419edfb26d8216df91a1e`).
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

### B. Independent Third-Party WebStone Benchmarks (Run by Maintainers on `v0.18.2`) & `v0.22.0` Self-Runs

**Independent third-party runs** measured by the [WebStone](https://webstone.lexmount.io/?track=webfetch) maintainers on `v0.18.2`:

| Independent Suite (Maintainer-Run on `v0.18.2`) | Diting Result | Rank / Reference | Source |
| --- | ---: | --- | --- |
| **WebMainBench (545 frozen pages)** | **67.53** overall (`103 ms` p50) | **#1 of 6 browsers** (`+12.00` vs. Moli `55.53`, `+17.67` vs. Chromium 156 `49.86`, `+20.26` vs. Lightpanda `47.27`) | [`webstone-site#56`](https://github.com/lexmount/webstone-site/pull/56#issuecomment-7979093738) |
| **LexBench Web Fetch (532 live tasks)** | **69.2%** Full / **83.3%** Main | **#1 of 6 local configurations** | [`webstone#515`](https://github.com/lexmount/webstone/pull/515) |

**`v0.22.0`–`v0.23.0` local self-runs** (distinct from the independent maintainer runs above; not an official third-party leaderboard submission):

| Local Self-Run Benchmark | Result | Breakdown / Comparison |
| --- | ---: | --- |
| **Speedometer 3.1 (`v0.23.0`, 10 iterations, Apple Silicon macOS)** | **40.15 PGO (`41.20` steady / `41.81` peak) · 35.61 plain release · 606.3 MB RSS** | **`13.2×`** vs. `v0.22.0` (`3.05`) and **`27.5×`** vs. `v0.20.0` (`1.46`); **overtakes Chrome 159 (`39.10`, `1,548.3 MB` RSS) on `13/20` suites** at **`-60.8%`** RSS (`25.02 ms` geomean, **9/9 BIT-EXACT** DOM+Canvas pixel parity) |
| **WebMainBench 545-Page Live Browser + Official Scorer (`v0.22.0`, `use_llm=false`)** | **545 / 545 (100.0% OK) · 81.82 overall** | **`+6.54`** vs. `v0.21.0` (`75.28`), **`+14.29`** vs. independent WebStone `v0.18.2` (`67.53`), **`+26.29`** ahead of #2 Moli (`55.53`). Metrics: `text_edit` **`73.83`**, `code_edit` **`92.31`**, `table_edit` **`82.43`**, `table_TEDS` **`72.72`**, `formula_edit` **`87.80`**; latency p50 **`108.1 ms`** |

### C. Native W3C WebDriver BiDi (Official Upstream WPT `webdriver/tests/bidi` `wdspec`)

Diting exposes a native W3C WebDriver BiDi WebSocket face on the same `:8089` port as REST, CDP, and W3C WebDriver Classic — supporting both **standalone BiDi** (`GET /session`) and **Classic `webSocketUrl: true` upgrade handoff** (`POST /session` → `GET /session/{sessionId}` sharing the same isolated cookie jar, HTTP cache, storage partition, and window handles; detaching the WebSocket keeps the Classic session alive).

Measured in **`v0.22.0`** (`22e718f2`) against unmodified official upstream WPT `webdriver/tests/bidi` (`wpt @ 632168c802`, **`74/74` shards completed, `0` errors, `0` shard timeouts, `123.08s`**, `WDSPEC_TIMEOUT=10` aligning with upstream `wpt.fyi` `# META: timeout=long`, `pytest` + official `wptserve`; even under the stricter 6s cap excluding 7 upstream `# META: timeout=long` `reload/wait.py` tests, Diting scores **`97.5%`**):

| Upstream WPT BiDi Domain | Passed / Total | Pass Rate | Highlights |
| --- | ---: | ---: | --- |
| **`errors`** | **2 / 2** | **100.0%** | Unknown module & command error handling |
| **`browser`** | **314 / 314** | **100.0%** | All 5 shards 100% (`create_user_context`, `set_download_behavior`, `set_client_window_state`, `remove_user_context`, `get_client_windows`, `get_user_contexts`) |
| **`input`** | **735 / 736** | **99.9%** | `perform_actions` `659/659` (`100%`), `set_files` `49/49`, `release_actions` `13/13`, `file_dialog_opened` `14/15` |
| **`storage`** | **345 / 348** | **99.1%** | `set_cookie` `110/110`, `delete_cookies` `119/120`, `get_cookies` `116/118` |
| **`script`** | **1,296 / 1,325** | **97.8%** | `add_preload_script` `123/125`, `call_function` `598/601`, `evaluate` `439/445`, `realm_created` `29/37`, `disown` `49/49`, `message` `5/5` |
| **`browsing_context`** | **1,252 / 1,287** | **97.3%** | `print` `137/137` (`100%`), `load` `19/19` (`100%`), `dom_content_loaded` `12/12` (`100%`), `navigation_committed` `25/25` (`100%`), `navigation_failed` `14/14` (`100%`), `navigate` `120/121` (`99.2%`), `reload` `41/42` (`97.6%`) |
| **`session`** | **127 / 132** | **96.2%** | `capabilities` `12/12` (`100%`), `unsubscribe` `53/53` (`100%`), `status` `1/1` (`100%`) |
| **`network`** | **1,379 / 1,437** | **96.0%** | `set_cache_behavior` `27/27` (`100%`), `continue_response` `212/212` (`100%`), `add_data_collector` `65/65` (`100%`), `continue_with_auth` `45/45` (`100%`) |
| **`log`** | **89 / 93** | **95.7%** | Structured `console` args, `stackTrace`, uncaught `ErrorEvent`, buffered replay |
| **Total (`74/74` shards)** | **5,539 / 5,674** | **97.6%** | **#1 globally** ahead of Chrome 159 (`96.0%`) & Firefox 162 (`95.6%`); **`+4.6 pp` / `+261`** vs. `v0.21.0` (`93.0%` / `5,278`), **`0` errors, `0` shard timeouts, `123.08s`** (`+2,342` over Day-1 baseline `3,197/5,633`) |

- Commands serialize FIFO per browsing context while pause resolvers (`network.continue*`, `network.provideResponse`, `network.failRequest`, `browsingContext.handleUserPrompt`, `session.*`, `browser.close`) run on a non-blocking fast lane, verified end-to-end over loopback WebSockets in [`crates/diting-browser/src/bidi/tests.rs`](crates/diting-browser/src/bidi/tests.rs).

### D. `wpt.fyi` Reference Context (Aligned Stable Chrome 159 / Firefox 162 / Safari 27.3)

For transparent context against shipping desktop browsers, below is an exact path-for-path query of the latest aligned **`wpt.fyi` stable** runs (`rev 378208ebc4`, `2026-12-18`: Chrome `159.0.8154.112` run `5894267609022464`, Firefox `162.0.1` run `6233913085919232`, Safari `27.3` run `5932233467363328`) alongside Diting `v0.22.0` (local `wptserve` on `rev 632168c802`, `WDSPEC_TIMEOUT=10` aligning with `wpt.fyi` `# META: timeout=long`; `97.5%` under the stricter 6s cap):

| W3C WebDriver BiDi Domain (`/webdriver/tests/bidi/*`) | Diting `0.22.0` | Chrome `159` Stable | Firefox `162` Stable | Safari `27.3` Stable |
| --- | ---: | ---: | ---: | ---: |
| **`errors`** | **2 / 2 (100.0%)** | 2 / 2 (100.0%) | 2 / 2 (100.0%) | 0 / 2 (0.0%) |
| **`browser`** | **314 / 314 (100.0%)** | 279 / 312 (89.4%) | 222 / 288 (77.1%) | 0 / 180 (0.0%) |
| **`input`** | **735 / 736 (99.9%)** | 720 / 731 (98.5%) | 717 / 731 (98.1%) | 0 / 328 (0.0%) |
| **`storage`** | **345 / 348 (99.1%)** | 348 / 348 (100.0%) | 347 / 348 (99.7%) | 0 / 99 (0.0%) |
| **`script`** | **1,296 / 1,325 (97.8%)** | 1,143 / 1,158 (98.7%) | 1,143 / 1,155 (99.0%) | 0 / 772 (0.0%) |
| **`browsing_context`** | **1,252 / 1,287 (97.3%)** | 1,147 / 1,238 (92.6%) | 1,151 / 1,277 (90.1%) | 0 / 869 (0.0%) |
| **`session`** | **127 / 132 (96.2%)** | 132 / 132 (100.0%) | 131 / 132 (99.2%) | 0 / 132 (0.0%) |
| **`network`** | **1,379 / 1,437 (96.0%)** | 1,364 / 1,430 (95.4%) | 1,424 / 1,435 (99.2%) | 0 / 1,173 (0.0%) |
| **`log`** | **89 / 93 (95.7%)** | 91 / 93 (97.8%) | 83 / 93 (89.2%) | 0 / 93 (0.0%) |
| **BiDi Total (9 domains)** | **5,539 / 5,674 (97.6%)** | **5,226 / 5,444 (96.0%)** | **5,220 / 5,461 (95.6%)** | **0 / 3,648 (0.0%)** |

- **47 Tier-A WPT suites path-for-path reference** (`10,198` overlapping paths on `wpt.fyi` stable rev `378208ebc4`): Diting `0.23.0` `9,676 / 10,229` (`94.59%`, `99.58%` subtests; `v0.22.0` `9,671 / 10,229 = 94.54%`) vs. Chrome `159` Stable `8,887 / 10,198` (`87.14%`, `98.56%` subtests), Firefox `162` Stable `8,505 / 10,198` (`83.40%`, `97.90%` subtests), Safari `27.3` Stable `8,160 / 10,198` (`80.02%`, `97.63%` subtests).
- *Mandatory methodology disclosure*: Do **not** read the 47-suite Tier-A aggregate as claiming Diting exceeds Chrome on general browser compatibility. Diting's higher aggregate on this curated 47-suite slice reflects (1) shipping draft/modern specs not yet enabled by default in Chrome 159 Stable (`webmcp` `98.8%` vs `1.2%`, `WebCryptoAPI` Modern Algorithms `100%` vs `56.5%`, `compression` brotli `100.0%` vs `26.3%`) and (2) `wpt.fyi` CI skips (`184` skipped tests on Chrome, mainly `websockets` HTTP/3 variants). On core mature HTML/DOM suites, Chrome 159 Stable still leads Diting (e.g., `html/dom` `84.7%` vs `68.7%`, `domparsing` `84.7%` vs `76.8%`, `html/semantics/forms` `91.2%` vs `84.2%`, `html/semantics/scripting-1` `93.9%` vs `87.4%`, `performance-timeline` `96.9%` vs `81.2%`).

---

## 3. Isolated-World, Security & Dependency Hygiene Invariants

- **4-realm isolated-world parity**: main world, CDP `Page.createIsolatedWorld` sandboxes, real per-`<iframe>` child `v8::Context` realms, and Web Workers — statically guarded by [`scripts/gate_realm.py`](scripts/gate_realm.py) and [`scripts/gate_borrow.py`](scripts/gate_borrow.py).
- **Zero `unsafe` in product/protocol faces**: enforced by [`scripts/audit_layers.py`](scripts/audit_layers.py) (rule R3) on every commit.
- **Minimal, duplicate-free dependency tree & BoringSSL consolidation (`v0.23.0`)**: `Cargo.lock` sits at **`417` packages** (**`-71`** vs. `v0.20.0`'s `488`; `+4` `naga` GLSL ES 3.00 frontend crates over `v0.22.0`'s `413` for native GPU WebGL2 3D), **`0`** runtime multi-version duplicate crates in the default `stealth,screenshot` release binary (`138.4 MiB` / `145,153,408 bytes`, `aarch64-apple-darwin`), 100% `deno_*`-free, `axum 0.8` with native RFC 6455 WS upgrade on `tokio-tungstenite 0.30`. All **WebCrypto & SRI** operations are consolidated onto **BoringSSL (`btls-sys`)**, retiring **19 direct RustCrypto crates** (`aes`, `aes-gcm`, `cbc`, `ctr`, `sha1/2/3`, `hmac`, `hkdf`, `pbkdf2`, `rsa`, `p256/384/521`, `ed25519-dalek`, `x25519-dalek`, `signature`, `pkcs8`, `ecdsa`) with **`WebCryptoAPI 338/338 (100.00%)`** verified on upstream WPT.
- **Transport & TLS**: production BoringSSL (`btls-sys`) / `rustls` with Chrome 158 TLS/H2 JA4 profiles, zero custom unaudited cryptography.

---

## 4. What Is Not There Yet (Honest Gaps)

- **Remaining `2.4%` (`135 / 5,674`) W3C WebDriver BiDi `wdspec` edge cases (`97.6%` overall, #1 globally)**: In `v0.22.0`, `browser` reached `314/314` (`100%` across all 5 shards), `browsingContext.print` reached `137/137` (`100%`), `load`/`dom_content_loaded`/`navigation_committed`/`navigation_failed` reached `100%`, `session.capabilities` reached `12/12` (`100%`), and `network.set_cache_behavior` reached `27/27` (`100%`). The remaining `135` edge cases concentrate in `network` cached/redirect event corner cases (`58` of `1,437`), `browsing_context` multi-frame/cross-origin edge cases (`35` of `1,287`), `script` `realm_created`/worker/sandbox corner cases (`29` of `1,325`), `session` (`5`), `log` (`4`), `storage` (`3`), and `input` (`1`).
- **Video frame decoding**: Container metadata (`HTMLVideoElement`/`HTMLAudioElement`, MP4/MOV/WebM duration/dimensions/`TimeRanges`/`seeking`) is parsed natively in Rust and `AudioContext` ships a real-time 48 kHz stereo DSP mixer (`v0.23.0`), while live compressed video stream decoding (`H.264`/`VP9`/`AV1`) is not decoded.
- **Full Chromium CSS pixel-for-pixel parity**: Diting's own CSS/layout/paint/GPU stack covers flexbox, grid, tables, transforms, `backdrop-filter`, SVG, Canvas 2D, real GPU WebGL2 3D (`--features gpu`, GLSL ES 3.00 → WGSL via `naga`), and bundled CJK fonts, while complex legacy layouts (subgrid, exotic CSS Houdini, obscure WebGL extensions) can still differ from Chrome.
- **Hardware GPU (`--features gpu`)**: Opt-in on macOS Metal, Linux Vulkan/GLES (Turnip/Panfrost/Mesa), and Windows DX12; prebuilt default musl static releases stay pure CPU for maximum portability, with opt-in `aarch64-unknown-linux-gnu-gpu` builds available for GPU-enabled Linux devices.
