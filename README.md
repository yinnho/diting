# Diting

[![yinnho/diting MCP server](https://glama.ai/mcp/servers/yinnho/diting/badges/score.svg)](https://glama.ai/mcp/servers/yinnho/diting)

**The information engine built for agents.** One Rust binary, zero Chromium, zero Docker. See, read, find, act, remember.

```bash
curl -fsSL https://raw.githubusercontent.com/yinnho/diting/main/install.sh | sh
diting  # → HTTP on :8089, everything below is plain REST
```

<video src="https://github.com/yinnho/diting/releases/download/v0.7.0/diting-vs-competitors-2026-09.mp4" controls muted width="720"></video>

## Why agents need their own information engine

Existing "browser automation" was built for humans or one-shot scraping. Agents need five things at once — **see, read, find, act, remember** — and they need them cheap:

- **5.4× – 7.6× faster** to agent-usable text than headless Chrome (internal benchmark, same 20 pages, same network: p50 532 ms vs 4,053 ms on a good network; 2,192 ms vs 11,854 ms on a slow network)
- **~25 MB cold start, <40 MB in everyday static use** (measured whole-process); even a heavy JS page runs ~150 MB against Chrome's ~2 GB **per page**
- **Zero hard failures** where Chrome's dump-DOM produced nothing

An agent's total cost is information-engine efficiency × model efficiency. This is the engine half.

## Ecosystem compatibility (Lexbench 0.4.2)

Measured on the full 1,928-task [Lexbench-Headless-Browser](https://github.com/lexmount/Lexbench-Headless-Browser) (`0.4.2`) suite spanning raw CDP, WebDriver Classic, 14 pinned L1 driver/tool suites (Playwright, Puppeteer, Selenium, chromedp, rod, chromiumoxide, Ferrum, pydoll, cdp-use, Stagehand, Chrome DevTools MCP, chrome-remote-interface, agent-browser, agent-browser scenarios), and 3 L2 web-platform suites (188 semantic checks):

| Engine | Version | Passed / Total | Pass rate |
| --- | --- | ---: | ---: |
| **Diting** | **0.12.1 (`dab532f4`)** | **1,926 / 1,928** | **99.90%** |
| [Moli](https://github.com/lexmount/moli) | 1.1.17 | 1,795 / 1,928 | 93.10% |
| [Lightpanda](https://github.com/lightpanda-io/browser) | 1.0.1 | 1,569 / 1,928 | 81.38% |
| [Obscura](https://github.com/h4ckf0r0day/obscura) | 0.2.4 | 1,161 / 1,928 | 60.22% |

- **17 / 18 subsets at 100.00%**: all 14 external L1 driver/tool suites (`l1.playwright` 142/142, `l1.puppeteer` 143/143, `l1.selenium` 87/87, `l1.agent_browser_tool` 78/78, `l1.chrome_devtools_mcp` 90/90, `l1.chromedp`/`rod`/`chromiumoxide`/`ferrum`/`pydoll`/`cdp_use`/`stagehand`/`chrome_remote_interface` 92/92 each, `l1.agent_browser_scenarios`) plus all 3 L2 web-platform suites `l2.web_platform`, `l2.playwright`, and `l2.puppeteer` (`188 / 188`).
- **`l1.raw_cdp`: 373 / 375 (99.47%)** with native V8 Inspector (`Debugger.*` 26/26, `Profiler.*` 11/11, `Tracing.*` 3/3) and native Service Worker runtime (`FetchEvent` interception + `Network.setBypassServiceWorker`).
- **Only 2 remaining tasks**: both require `Browser.getVersion().product` to contain `"Chrome"` (Diting honestly reports `diting/<version>`).
- *Methodology*: competitor figures are from Lexbench's published `0.4.2` report (`four_engine_full_20261016b`, `k=3`); Diting was measured in a single full run (`diting_dab532f4_full1928`, `seed=official20260709`, `--score-mode independent`, `k=1`, 3m17s, re-verified on `v0.13.x`) with `cargo build --release -p diting-browser --features screenshot`.

## Web platform, WebMCP & extraction (`v0.13.2`)

- **`moli-wpt-compat` fixture suite (1,311 cases: 866 upstream + 445 ported)**: **1,278 / 1,311 (97.48%)** at the default 15s cap and **1,280 / 1,311 (97.64%)** at the 60s cap (`695f6df8`), with **34 core sub-suites at 100%** (`upstream/html` 139/139, `upstream/WebCryptoAPI` 205/205 with pure-Rust Ed448/X448 & AES-192, `upstream/dom` 66/66, `upstream/fetch` 31/31, `upstream/FileAPI` 27/27, `ported/navigation` 29/29, `upstream/webstorage` 18/18, `ported/indexeddb` 17/17, `upstream/url` 17/17, `upstream/xhr` 15/15, `ported/websockets` 12/12, `ported/sharedworker` 12/12, `upstream/css` 4/4). The standalone runner is checked in at `tools/diting-wpt-runner/`.
- **Native WebMCP (enabled by default)**: imperative API (`document.modelContext`), declarative HTML form tools (`SubmitEvent.agentInvoked` / `respondWith()`, `:tool-form-active` / `:tool-submit-active`), and the CDP `WebMCP` domain (`enable`, `disable`, `invokeTool`, `cancelInvocation`, lifecycle events) — **69 / 71 (97.18%)** at 15s cap and **71 / 71 (100%)** at 60s cap.
- **CDP smoke (`final12_cdp_smoke_65`)**: **61 / 61 (100.0%)** runnable engine groups passing (65 total groups minus 3 intentional security/policy differences and 1 harness script ignoring `--endpoint`), 0 panics; 6 core groups at **269 / 269 (100%)**.
- **WebMainBench (545 pages, `use_llm=False`)**: upstream `DitingExtractor` merged in `opendatalab/WebMainBench#78` (`corrected-545`: 43.17% overall, 90.43% `code_edit`, n=110); latest local run scores **44.62%** strict overall / **68.40%** valid-GT overall (**93.43%** `code_edit`, n=107) at p50 **12.3 ms/page**.
- **Idle CPU**: **0.00%** with 0–1 idle sessions and **0.25%** with 5 idle sessions (no periodic idle V8 GC spin).

## What it does

- **Full web engine, no Chromium** — V8 + an owned Rust HTTP/CSS/layout/paint stack in one binary. Screenshots and rendering are built in; there is nothing to download and nothing to sandbox. Drove the most popular Chrome-based agent browser for a day and wrote down the difference first-hand: [WHY-NO-CHROMIUM.md](WHY-NO-CHROMIUM.md) — 2.4× faster cold start, one dependency instead of a second browser, flat memory curve, receipts per response
- **Real TLS fingerprints** — production-grade impersonation that passes edge checks where fingerprint-less engines eat 403s; CAPTCHA and challenge pages are detected, waited on, and reported instead of handed over as content
- **Stateful sessions** — login state injects, exports, and survives restarts. The same session id comes back logged in
- **Tiered rendering** — static pages answer in ~100 ms; V8 spins up only when a page actually needs JS. Every response says which tier served it
- **Meta-search** — 21 native engines across 7 categories (including the Chinese web), merged and deduplicated; reads land with section-level snippets
- **Flows** — a multi-step interaction an agent figured out becomes a replayable JSON document: reruns cost zero model tokens
- **Documents & video** — deterministic markdown → HTML + diagrams, byte-identical by construction; page sets export to PDF / PPTX / DOCX and timeline MP4 video
- **Out-of-process plugins** — optional local extensions (`~/.diting/plugins/<id>/plugin.json`, see [`PLUGIN_PROTOCOL.md`](PLUGIN_PROTOCOL.md)) add custom routes or additive private `search_providers` over loopback HTTP (`GET /plugins`, disable all via `DITING_NO_PLUGINS=1`) while keeping the core binary 100% self-contained
- **Receipts** — every fetch reports its tier, redirect trail, and content hash. Agents act on what actually happened
- **Local memory** — fetch/search cache (SQLite FTS5) with CJK matching, so re-reads don't re-pay

## Quick start

```bash
# One-line installer: macOS (Apple Silicon / Intel), Linux (x86_64 / arm64), Windows (git-bash)
curl -fsSL https://raw.githubusercontent.com/yinnho/diting/main/install.sh -o install.sh
less install.sh && sh install.sh

# Or build from source (full features)
cargo build --release --features stealth,screenshot

diting &  # listening on :8089
curl :8089/health          # → {"status":"ok","engine":"diting"}
curl -X POST :8089/fetch -d '{"url":"https://example.com"}' | jq -r .markdown
curl -X POST :8089/search -d '{"query":"rust browser engine"}' | jq '.results[:3]'
curl -X POST :8089/session/create -d '{"url":"https://example.com"}'  # → session_id
```

Playwright attaches over CDP on the same port. `/json/version` reports `diting`; the page user agent stays Chrome.

```js
import { chromium } from "playwright";

const browser = await chromium.connectOverCDP("http://127.0.0.1:8089");
const context = browser.contexts()[0];
const page = context.pages()[0] ?? await context.newPage();
await page.goto("https://example.com");
console.log(await page.evaluate(() => document.body.innerText));
await page.screenshot({ path: "page.png" });
await browser.close();
```

This slice is that path, plus `locator.click()`, `locator.fill()`, and `page.setContent()`. An off-screen target is scrolled into view. Several CDP clients can connect at once. Closing a connection closes the pages that connection opened.

## Where it sits

Computer-use agents come in two layers: GUI-layer stacks drive a whole desktop; **engine-layer** browsers make the page itself the machine. Diting is the engine layer — DOM actions in, structured state out, one process per session instead of a VM. It is a real-time retrieval instrument, not a crawler: no link-following recursion, built-in per-domain budgets, robots.txt opt-in.

Self-host under Apache-2.0 — a single local binary, zero external runtime dependencies.

## Documentation

- [Agent guide & route reference](SKILL.md) · [Plugin Protocol v1](PLUGIN_PROTOCOL.md) · [install for LLM agents](llms-install.md)
- Works with existing Firecrawl clients (`/v1/scrape`) and any HTTP client — no SDK required

## Star History

[![Star History Chart](https://api.star-history.com/svg?repos=yinnho/diting&type=Date)](https://star-history.com/#yinnho/diting&Date)

## Acknowledgements

diting's JavaScript runtime layer builds on work from the
[Obscura](https://github.com/h4ckf0r0day/obscura) project (Apache-2.0). Many
compatibility fixes track Obscura changes and are credited in source comments as
`upstream <commit>`. See [`NOTICE`](NOTICE).

## License

Apache-2.0 — see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE).
