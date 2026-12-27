![Diting, the information engine built for agents. One Rust binary, own V8, no Chromium.](web/brand/social-preview-diting.png)

# Diting

English | [中文](README.zh-CN.md)

**The information engine built for agents.** One Rust binary, zero Chromium, zero Docker. See, read, find, act, remember.

[![Indexed on TensorBlock MCP Index](https://mcp-index.tensorblock.co/v1/servers/github-yinnho-diting-f2ffe989/badge.svg)](https://www.tensorblock.co/mcp/servers/github-yinnho-diting-f2ffe989)
[![HOL Guard](https://hol.org/api/registry/badges/plugin?slug=yinnho%2Fditing&metric=release&format=svg)](https://hol.org/registry/plugins/yinnho%2Fditing?utm_source=hol_marketplace&utm_medium=plugins_badge&utm_campaign=plugins&utm_content=yinnho%2Fditing&ref=plugin-author-be99b4fc)

[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust 1.101.0 · Edition 2024](https://img.shields.io/badge/Rust-1.101.0_%C2%B7_Edition_2024-dea584?logo=rust&logoColor=white)](rust-toolchain.toml)
[![V8 15.8 · Chrome 158](https://img.shields.io/badge/V8-15.8_%C2%B7_Chrome_158-4285f4?logo=v8&logoColor=white)](crates/diting_runtime/Cargo.toml)
[![Release](https://img.shields.io/github/v/release/yinnho/diting)](https://github.com/yinnho/diting/releases/latest)
[![Listed on Awesome WebMCP Sites](https://img.shields.io/badge/Listed_on-Awesome_WebMCP_Sites-0b6e4f)](https://github.com/LF3551/awesome-webmcp-sites)
[![Listed on mcpservers.org](https://mcpservers.org/badge.svg)](https://mcpservers.org/servers/yinnho/diting)
[![Glama MCP server](https://glama.ai/mcp/servers/yinnho/diting/badges/score.svg)](https://glama.ai/mcp/servers/yinnho/diting)
[![Listed on Rustyard](https://rustyard.store/badge.svg)](https://rustyard.store/apps/diting/)
[![X](https://img.shields.io/badge/X-%40aginxbrowser-black?logo=x)](https://x.com/aginxbrowser)

```bash
brew install yinnho/tap/diting
# or universal 5-platform installer (or zero-install via `npx -y @yinnho/diting ...`):
curl -fsSL https://diting.aginx.net/install.sh -o install.sh && sh install.sh

# Zero-server one-shot CLI (full V8 15.8 + Stealth + optional Metal/Vulkan GPU)
diting markdown example.com                                         # → clean Agent Markdown
diting html example.com                                             # → JS-rendered HTML
diting extract example.com --spec '{"title":"h1","about":"p"}'      # → structured JSON via CSS spec
diting screenshot example.com -o page.png --full-page               # → PNG screenshot
diting pdf example.com -o page.pdf                                  # → paginated vector PDF
diting search "rust browser engine" --limit 5                       # → 21-engine meta-search

# Daemon, MCP & Generative UI
diting setup claude-code                     # → 1-command MCP setup (also: cursor, opencode, codex, windsurf, vscode)
DITING_BIND=127.0.0.1:8089 diting serve      # → HTTP, CDP, WebDriver Classic & BiDi (GET/POST /session), Firecrawl v1/v2 & native WebMCP on :8089
diting mcp                                   # → built-in MCP JSON-RPC 2.0 stdio server (16 tools, zero Node.js)
diting ui-check examples/agent-ui/2048.html  # → sandboxed Generative UI self-check gate (JSON verdict, 50ms watchdog)
diting preview examples/agent-ui/snake.html  # → instant clickable/playable Agent-HTML preview in any browser
```

**One-click MCP install:** [Install in Cursor](https://cursor.com/en/install-mcp?name=diting&config=eyJjb21tYW5kIjoibnB4IiwiYXJncyI6WyIteSIsIkB5aW5uaG8vZGl0aW5nIiwibWNwIl19) · [Install in VS Code](https://insiders.vscode.dev/redirect/mcp/install?name=diting&config=%7B%22name%22%3A%22diting%22%2C%22type%22%3A%22stdio%22%2C%22command%22%3A%22npx%22%2C%22args%22%3A%5B%22-y%22%2C%22%40yinnho%2Fditing%22%2C%22mcp%22%5D%7D) · Claude Code: `/plugin install diting --marketplace yinnho/diting` · [Conformance scorecard](CONFORMANCE.md) · [Benchmarks](BENCHMARKS.md)

[![Diting v0.19.0 — 103 Milliseconds: Rust 1.101.0 (Edition 2024) + V8 15.8 (Chrome 158) in one binary, zero Chromium, 7.1 MB cold RAM / 56.2 MB for 10 concurrent V8 tabs, 5.25x Tailwind 4K, 92.40% upstream WPT Tier-A (47 suites), and #1 on independent WebStone WebMainBench (67.53, 103 ms p50 = 14.2x faster than Chromium 156)](https://diting.aginx.net/videos/v0190-film-b-103ms.gif)](https://diting.aginx.net/videos/diting-v0190-film-b-103-milliseconds-en.mp4)

*v0.19.0 Launch Films (1080p MP4): [**103 Milliseconds (28s)**](https://diting.aginx.net/videos/diting-v0190-film-b-103-milliseconds-en.mp4) ([X post](https://x.com/aginxbrowser/status/2136498334604902588)) · [Inside One Binary (32s)](https://diting.aginx.net/videos/diting-v0190-film-a-inside-one-binary-en.mp4) · [10 Agents, 56 MB (34s)](https://diting.aginx.net/videos/diting-v0190-film-c-10-agents-56mb-en.mp4) · [v0.18.4 Overview](https://diting.aginx.net/videos/v0184-agent-demo.mp4) · Live 47-suite WPT scorecard (`v0.22.0`: **94.54%** / `9,671 / 10,229`, **10 suites 100%**, **99.58%** subtests, **36 ≥ 90%**, **43 ≥ 80%**, **9m30s** · BiDi **97.6% #1 globally**): [diting.aginx.net/wpt.html](https://diting.aginx.net/wpt.html) · [SCORECARD.md](tools/diting-wpt-runner/SCORECARD.md) · [Homepage](https://diting.aginx.net/)*

## Why agents need their own information engine

Existing "browser automation" was built for humans or one-shot scraping. Agents need five things at once — **see, read, find, act, remember** — and they need them cheap:

<p align="center">
  <img src="web/charts/fig9-v0180-engine-comparison-en.png" width="760" alt="Where each agent browser is strong: 6 self-hosted engines (Diting v0.18, Crawl4AI, Lightpanda, Chrome/Playwright, Firecrawl, Browser Use) across 7 real-world dimensions — Low memory, Load speed, Token efficiency, Web compatibility, Multi-tab density, Zero-deps deploy, and Built-in agent stack. Measured vs Chrome: 11.8 MB vs 820 MB cold RSS, -92.0% LLM tokens, 7.6x faster to agent text, 99.9% Lexbench and 81.2% WPT with zero Chromium.">
</p>

- **#1 on independent third-party [WebStone](https://webstone.lexmount.io/?track=webfetch) benchmarks (measured by maintainers on `v0.18.2`) + `v0.22.0` `81.82` self-run**: **#1 of 6 browsers on WebMainBench (545 frozen pages)** at **67.53 overall** (`+12.00` over Moli `55.53`, `+17.67` over Chromium 156 `49.86`, `+20.26` over Lightpanda `47.27`; p50 **`103 ms`** = **4.4×** faster than Moli & **14.2×** faster than Chromium, [`webstone-site#56`](https://github.com/lexmount/webstone-site/pull/56#issuecomment-7979093738)), and **#1 of all 6 local configurations on LexBench Web Fetch (532 live tasks)** at **69.2% Full content** / **83.3% Main content** ([`webstone#515`](https://github.com/lexmount/webstone/pull/515)). Separately, `v0.22.0`'s live-browser + official-scorer self-run reaches **`545/545` (`100.0%` OK) and `81.82` overall** (`+6.54` vs. `v0.21.0`'s `75.28`, `+14.29` vs. published `v0.18.2` `67.53`, `+26.29` ahead of #2 Moli `55.53`; `text_edit 73.83`, `code_edit 92.31`, `table_edit 82.43`, `table_TEDS 72.72`, `formula_edit 87.80`, p50 `108.1 ms`)
- **7.1 MB cold RAM, 56.2 MB for 10 concurrent V8 sessions** (`-96%` vs. Headless Chrome's `~1.8+ GB`), closing back down to `14.9–15.3 MB` — and on **Speedometer 3.1 (`v0.22.0`, 3 iterations)**, score climbs to **`3.05`** (**`+22.5%`** vs. `v0.21.0`'s `2.49`, **`+108.9%`** vs. `v0.20.0`'s `1.46`; `37.55s`, `TodoMVC-jQuery -31.0%`, `Lit-Complex-DOM -17.6%`) while **Peak RSS drops to `723.7 MB`** (**`-61.3%`** vs. `v0.20.0`'s `1,868.9 MB`; `< 50%` of headless Chrome's `1,548.3 MB`)
- **5.4× – 7.6× faster** to clean Markdown/citations than headless Chrome, using **92.0% fewer model context tokens** (`1,517` vs `18,907` tokens across 10 multi-step agent tasks)
- **One command, every protocol — #1 globally on W3C WebDriver BiDi**: `diting setup <client>` wires **16 built-in MCP tools** (zero Node.js) into Claude Code, Cursor, OpenCode, Codex, Windsurf, VS Code, or Claude Desktop — while `:8089` serves **Firecrawl v1/v2**, **Playwright CDP** (`99.90%` Lexbench 0.4.2 parity), **W3C WebDriver Classic & BiDi** (`GET /session` & `POST /session` with `webSocketUrl: true`, **`97.6%` / `5,539 / 5,674` passing across `74/74` shards, `0` errors, `0` timeouts, `123.08s`** on official upstream WPT `webdriver/tests/bidi` — **#1 globally ahead of Chrome 159 Stable `96.0%` & Firefox 162 Stable `95.6%`**; `97.5%` even under the stricter 6s cap), **21-engine meta-search**, and **native W3C WebMCP** (`ToolManager`, `ToolSource.ready`, `[Serializable] ToolExecutionError`)
- **Engine-first standards, BoringSSL consolidation & hygiene**: **`94.54%`** (`9,671 / 10,229`, **`+1`** vs `v0.21.0`, **`+70`** vs `v0.20.0`, **`99.58%`** subtests, **`93.84%`** non-`encoding` / **`98.12%`** subtests, **`10` suites at `100.0%`**, **`36` suites ≥ 90%**, **`43/47` suites ≥ 80%**, **`9m 30s`** single unadjusted run) across 47 curated official upstream WPT Tier-A suites (downloadable `wpt.fyi` `v0.22.0` [**`wptreport.json.gz`**](https://diting.aginx.net/wpt/wptreport-v0.22.0-tier-a-47-suites.json.gz)), **`82/83` (`98.80%`)** on `/webmcp/`, **`97.6%` (`5,539/5,674`)** on official WPT `webdriver/tests/bidi`, 4-realm isolated-world parity, **all WebCrypto & SRI consolidated onto BoringSSL (`btls-sys`) retiring 19 direct RustCrypto crates with `WebCryptoAPI 338/338 (100.00%)`**, **`Cargo.lock` trimmed to `413` packages (`-45` vs `v0.21.0`, `-75` vs `v0.20.0`, `0` runtime duplicates, `126.33 MiB` release binary)**, WebStone Headless L2 **181/181 (100%)** & Playwright **133/133 (100%)**, and **50/50** Round-3 security/UB audit findings cleared
- **Hardware GPU 2D & Canvas 2D (`--features gpu`) + Modern Rust 1.101.0 · Edition 2024 · V8 15.8**: Stage B2 `wgpu` Metal/Vulkan/GLES/DX12 rasterizer delivers **14.56×** faster 1080p glassmorphism (`10.08 ms` / **100–111 FPS** vs `146.75 ms` CPU) and **4.91×** faster full-res Canvas 2D (`4.4 ms/frame`, `diff_px_gt8 = 0`), alongside Stage A+ multi-core tile rasterization, zero-server one-shot CLI (`markdown`/`html`/`extract`/`screenshot`/`pdf`/`links`/`search`/`eval`) & `npx -y @yinnho/diting`, and Generative UI (`ui-check`, `preview`, UDS/SHM compositor)

<details>
<summary><strong>Detailed release engineering changelog (v0.16.2 – v0.22.0)</strong></summary>

- **#1 Globally on W3C WebDriver BiDi (`97.6%`), WebMainBench `81.82` Self-Run, Speedometer 3.1 `3.05` (`723.7 MB` RSS), BoringSSL Crypto Consolidation (`413` Crates) & `10×100%` WPT Tier-A (`v0.22.0`)**:
  - **W3C WebDriver BiDi `97.6%` (`5,539 / 5,674`, `+4.6 pp` / `+261` vs `v0.21.0`, `74/74` shards, `0` errors, `0` shard timeouts, `123.08s`, `WDSPEC_TIMEOUT=10` aligning with upstream `wpt.fyi` `# META: timeout=long`) — #1 Globally**: overtakes **Chrome 159 Stable (`96.0%`, `5,226/5,444`)**, **Firefox 162 Stable (`95.6%`, `5,220/5,461`)**, and **Safari 27.3 Stable (`0.0%`, `0/3,648`)** across all 9 domains (`errors` `2/2` 100.0%, `browser` `314/314` 100.0% across all 5 shards, `input` `735/736` 99.9%, `storage` `345/348` 99.1%, `script` `1,296/1,325` 97.8% [`add_preload_script` 123/125, `call_function` 598/601, `evaluate` 439/445], `browsing_context` `1,252/1,287` 97.3% [`print` 137/137 100%, `load` 19/19 100%, `dom_content_loaded` 12/12 100%, `navigation_committed` 25/25 100%, `navigation_failed` 14/14 100%, `navigate` 120/121 99.2%, `reload` 41/42 97.6%], `session` `127/132` 96.2% [`capabilities` 12/12 100%], `network` `1,379/1,437` 96.0% [`set_cache_behavior` 27/27 100%, `continue_response` 212/212 100%, `add_data_collector` 65/65 100%, `continue_with_auth` 45/45 100%], `log` `89/93` 95.7%; even under the stricter 6s cap excluding 7 upstream `# META: timeout=long` `reload/wait.py` tests, Diting scores `97.5%`).
  - **WebMainBench 545-Page Live Browser + Official Scorer (`81.82` self-run, `545/545` = `100.0%` OK)**: climbs **`+6.54 pts`** over `v0.21.0` (`75.28`), **`+14.29 pts`** over independent WebStone `v0.18.2` (`67.53` #1), and **`+26.29 pts`** ahead of #2 Moli (`55.53`) — `text_edit 73.83`, `code_edit 92.31`, `table_edit 82.43`, `table_TEDS 72.72`, `formula_edit 87.80`, p50 `108.1 ms` *(local self-run; independent WebStone `v0.18.2` `67.53` #1 remains separately cited)*.
  - **Speedometer 3.1 (`3.05`, `+22.5%` vs `v0.21.0` / `+108.9%` vs `v0.20.0` & `723.7 MB` Peak RSS)**: native V8 `ObjectTemplate` `HTMLCollection`/`NodeList`, bulk `innerHTML`/`DOMParser`, persistent iframe match index, and Taffy `calc()` drive 3-iteration Speedometer 3.1 from `2.49` (`47.6s`) to **`3.05`** (`37.55s`) while lowering Peak RSS to **`723.7 MB`** (**`-61.3%`** vs `v0.20.0`'s `1,868.9 MB`, less than half of headless Chrome's `1,548.3 MB` on the same Apple Silicon machine), slashing `TodoMVC-jQuery` by **`-31.0%`** (`1,117 → 771 ms`) and `TodoMVC-Lit-Complex-DOM` by **`-17.6%`** (`753 → 621 ms`).
  - **BoringSSL Consolidation & Dependency Slimming (`413` crates, `-45` vs `v0.21.0`, `-75` vs `v0.20.0`)**: consolidates all WebCrypto & SRI operations onto **BoringSSL (`btls-sys`)**, retiring **19 direct RustCrypto crates** (`aes`, `aes-gcm`, `cbc`, `ctr`, `sha1/2/3`, `hmac`, `hkdf`, `pbkdf2`, `rsa`, `p256/384/521`, `ed25519-dalek`, `x25519-dalek`, `signature`, `pkcs8`, `ecdsa`) with **`WebCryptoAPI 338/338 (100.00%)`** verified on upstream WPT, **`0` runtime duplicate crates**, and a **`126.33 MiB`** (`132,466,000 bytes`, `aarch64-apple-darwin`, `--features stealth,screenshot`) single release binary.
  - **Official Upstream WPT Tier-A `94.54%` (`9,671 / 10,229`, `10` suites at `100.0%`, `99.58%` subtests, `9m 30s`)**: `compression` returns to `38/38` (`100.0%`, `+1`), `resource-timing` rises to `159/169` (`94.1%`, `+1`), non-`encoding` 46 suites reach **`93.84%`** (`8,367 / 8,916`, subtests **`98.12%`**), and follow-up fix `22e718f2` clears the single `HTMLCollection-as-prototype.html` regression (`dom/collections/` verified `12/12 = 100%`, `60/60` subtests on final binary; unadjusted `9,671 / 10,229` kept verbatim matching [`wptreport-v0.22.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.22.0-tier-a-47-suites.json.gz)).

- **`94.54%` WPT Tier-A (`+69`), `93.0%` W3C WebDriver BiDi (`74/74` shards, `0` errors), WebMainBench `75.28` self-run, Speedometer 3.1 `+70.5%` / `-60.0%` RAM & `-30` Crate Slimming (`v0.21.0`)**:
  - **W3C WebDriver BiDi `93.0%` (`5,278 / 5,674`, `+4.8 pp` vs `v0.20.0`, `74/74` shards, `0` errors, `0` shard timeouts, `194.9s`)**: ships full popups, downloads (`browser.setDownloadBehavior 41/41`, `downloadWillBegin 8/8`, `downloadEnd 11/12`), `fromCache`, `input.fileDialogOpened` (`14/15`), screencast (`startScreencast 52/54`, `stopScreencast 7/7`), `historyUpdated` (`15/15`), `locateNodes` (`205/206`), `input.performActions` (`659/659`), and deadlock-free `navigationStarted` (`27/29`) / `navigationFailed` (`12/14`) across all 9 domains (`errors 100.0%`, `input 99.9%`, `browser 99.4%`, `storage 99.1%`, `log 95.7%`, `network 94.0%`, `script 93.9%`, `session 90.2%`, `browsing_context 84.0%`).
  - **Official Upstream WPT Tier-A `94.54%` (`9,670 / 10,229`, `+69` vs `v0.20.0`, `99.58%` subtests, `9m 48s`)**: non-`encoding` 46 suites climb to **`93.83%`** (`8,366 / 8,916`, subtests **`98.13%`**), driven by HTML Sanitizer / streaming HTML parsing, `<selectedcontent>`, ARIA reflection, `v8::Private` `dataset`, CSP3 DCL sweep, Fetch, and ResourceTiming (`html/dom +15` to 68.7%, `domparsing +14` to 76.8% / 93.1% subtests, `dom +11` to 89.2%, `forms +10` to 84.2%, `interactive-elements +7` to 87.5%, `CSP +4` to 97.7%, `fetch/api +4` to 96.7%, `resource-timing +4` to 93.5%, `encoding +1` to 99.3%; `9` suites 100% unadjusted [`compression` `37/38` unadjusted due to 1 transient `wptserve` timeout, `38/38` isolated], `36 ≥ 90%`, `43 ≥ 80%`). Downloadable `wpt.fyi` report: [`wptreport-v0.21.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.21.0-tier-a-47-suites.json.gz).
  - **WebMainBench 545-Page Live Browser + Official Scorer (`75.28` self-run, `545/545` = `100.0%` OK)**: principled main-content extraction, table fallback, and pre-JS rescue lift overall score **`+7.75`** over independent maintainer WebStone `v0.18.2` (`67.53` #1) and **`+19.75`** above #2 Moli (`55.53`) — `text_edit 71.85`, `code_edit 91.94`, `table_edit 70.70`, `table_TEDS 54.11`, `formula_edit 87.82`, p50 `103.5 ms` / mean `337.7 ms` *(self-run; independent WebStone `v0.18.2` `67.53` #1 remains separately cited)*.
  - **Speedometer 3.1 (`2.49`, `+70.5%` score & `-60.0%` Peak RSS to `747.8 MB`)**: eliminates the iframe GC retention leak and gates non-main-doc named sync, `<selectedcontent>`, and shadow-script scans to `O(1)` fast paths — lifting 3-iteration Speedometer 3.1 from `1.46` (`83.64s`) to **`2.49`** (`48.09s`), slashing Peak RSS from `1,868.9 MB → 747.8 MB` (less than half of headless Chrome's `1,548.3 MB`), and accelerating `Editor-CodeMirror` **`10.05×`** (`1,142.8 ms → 113.7 ms`) and `Perf-Dashboard` **`4.57×`** (`3,956.5 ms → 866.6 ms`).
  - **Engine Hygiene, Dependency Slimming & Compositor Hardening**: removes **30 external crates from `Cargo.lock` (`488 → 458`)** achieving **`0` runtime multi-version duplicate crates** in the default `stealth,screenshot` release binary; upgrades `axum 0.7 → 0.8` with a native ~100-line RFC 6455 WS upgrade on `tokio-tungstenite 0.30`; retires `deno_error` (100% `deno_*`-free), `unic-ucd-ident` (migrating `diting_urlpattern` to ICU4X `icu_properties 2.4`), `urlencoding`, `futures`, and unused `tower-http/cors`; moves `8.84 MiB` macOS static blobs into `__TEXT,__const` (`__DATA_CONST -78.2%`: `11.33 → 2.47 MiB`); extracts static `mcp_tools.json` (`-110 KiB __text`); fixes CSP `<img onerror>` fork-bomb and CLI exit `atexit` race (`_exit`); and ships UI compositor `object-fit`/Flex `<img>` clipping, 48 MiB async media LRU cache, inline `<svg>` `currentColor`, and soft watchdog isolation.

- **Native W3C WebDriver BiDi (`88.2%` official WPT `wdspec`), Stage B2 Metal/Vulkan GPU (`14.56×`), W3C WebMCP (`ToolExecutionError` + `ToolSource.ready`), `93.86%` WPT Tier-A in `9m 29s` & Zero-Server CLI (`v0.20.0`)**:
  - **Native W3C WebDriver BiDi (`4,916+ / 5,573` = `88.2%` on official upstream WPT `webdriver/tests/bidi`)**: ships standalone `GET /session` and Classic `POST /session` (`webSocketUrl: true`) upgrade handoff on `:8089` across 8 BiDi domains (`errors` `100%`, `storage` `99.1%`, `input` `96.7%`, `network` `92.3%`, `script` `91.0%`, `browser` `90.8%`, `session` `88.6%`, `log` `86.0%`, `browsingContext` `70.8%` / `locateNodes` `99.0%`) with zero `unsafe`, per-context FIFO + fast-lane pause resolvers, child iframe resolution, `network.setExtraHeaders`, `network.{addDataCollector,getData,disownData,removeDataCollector}`, `browser.{getClientWindows,setClientWindowState,setDownloadBehavior}`, full `RemoteValue` (`shadowRoot`/`children`/`internalId`/generators/proxies), CSP-safe `evaluate`/`callFunction`, and UAX #29 / PUA `input.performActions`.
  - **Stage B2 Hardware GPU Pipeline (`--features gpu`) + Stage A+ Multi-Core CPU Tile Rasterizer**: `wgpu` Metal/Vulkan/GLES/DX12 backend with half-res large-sigma blur, single-submission multi-dirty-rect batching, persistent GPU surface, and GPU-resident Canvas 2D + lazy `Path2D` (**14.56×** glassmorphism `10.08 ms` / `100–111 FPS`, **4.91×** Canvas 2D `88 ms` / 10,320 shapes, `4.88 ms` multi-dirty-rect DOM game, `diff_px_gt8 = 0` parity); plus Stage A+ parallel tile rasterization, multi-dirty-rect painting, and Pixel 5 real-device DOM/SVG/Flex/Canvas fixes (`95.4 ms → 31.0 ms`).
  - **W3C WebMCP Draft Leadership (`82/83` standard `98.80%`, `103/116` w/ tentative)**: adds `ToolManager` (`window.toolManager`), `ToolSource` + `ToolSource.ready` (W3C PR `#440` with overlapping `waitForToolsUntil` tracking and `FrozenArray` identity preservation), `Tool.prototype.execute()` (JSON + structured clone), and `[Exposed=Window, SecureContext, Serializable] ToolExecutionError : DOMException` (`27/27`, cross-origin `10/10`, structured `27/27`, Worker `messageerror` isolation).
  - **47-Suite Official Upstream WPT Tier-A (`93.86%+` in `9m 29s`, `-34.8%` faster)**: jumps to **`9,601+ / 10,229`** cases (`99.46%` subtests, `43/47` suites ≥ 80%) while cutting timeouts by **`-55.3%` (`123 → 55`)** and wall time from `14m 33s` → **`9m 29s`** (`websockets` `732/751` `+154`, `content-security-policy` `929/955` `+15`, `html/semantics/interactive-elements` `88/104` `+4`).
  - **Zero-Server One-Shot CLI, `npx @yinnho/diting` & Generative UI**: adds zero-server CLI commands (`diting markdown|html|extract|screenshot|pdf|links|search|eval`), npm launcher `@yinnho/diting`, `diting ui-check` / `diting preview` / UDS+SHM UI compositor face, HTML5 mouse drag-and-drop, and live WebSocket dirty-rect takeover.

- **Rust 1.101.0 + Edition 2024 + V8 15.8 (Chrome 158), `92.40%` WPT Tier-A (`+445` cases, `-21.9%` faster), 5.25× SPA perf & Playwright non-blocking click/file-chooser (`v0.19.0`)**: upgrades all 15 house crates to **Rust 1.101.0** / **Edition 2024** / Cargo `resolver = "3"` with reproducible `trim-paths = "object"` builds (0 leaked host paths) and upgrades the embedded JS engine to **`rusty_v8 158.1.0`** (**V8 `15.8.62.23` / Chrome 158**, 3,746/3,746 workspace tests green); lands the Rust 1.101 performance & layout/DOM waves pushing **Tailwind 4K** `570.6 ms → 108.7 ms` (**5.25×**), **`dispatchEvent` 5K** `192.63 ms → 19.25 ms` (**10.0×**), **`getComputedStyle` 1500** `39.75 ms → 15.75 ms` (**2.52×**), and **Reflow 5×** `108.4 ms → 67.5 ms` (**-37.7%**) with `77.0 ms` cold start and `11.3 ms` PNG screenshots; drives the 47-suite official upstream WPT Tier-A scorecard to **9,394 / 10,167 (`92.40%`, `+445` vs. `v0.18.4`, 0 regressions)** and **99.43%** subtests (**91.36%** non-`encoding`, **11 suites at 100%** adding `workers` 236/236 and `cors` 25/25, **36 suites ≥ 90%**, **41 ≥ 80%**) while slashing full-suite runtime **-21.9%** to **14m33s** (`872.8s`) with a downloadable `wpt.fyi` `wptreport-v0.19.0-tier-a-47-suites.json.gz`; seals 4-realm isolated-world membrane invariants (main world, CDP isolated worlds, child `<iframe>` realms, Workers) enforced by `scripts/gate_realm.py`; fixes real-browser ergonomics (iframe `setPointerCapture` coordinate mapping & `screenX`/`screenY`/`movementX`/`movementY`, realistic `performance.timing` deltas, WebGL2 `readPixels`/`toDataURL`/`MAX_*`, Chrome-compatible `Browser.getVersion().product`); and hardens Playwright/CDP navigation with native `diting#g:fcQueue` file-chooser drain + `<input type="file">` click activation, bounded parser-media loads (`MAX_CONCURRENT_PARSER_MEDIA = 12`), and a 25ms deferred link-nav window keeping post-click `CallOn`/`ReleaseObject`/`Page.enable` non-blocking ahead of slow navigations (`books.toscrape.com` click `11.9s timeout → 58–86 ms`; WebStone Headless L2 **181/181**, L1 `raw_cdp` **374/375**, Playwright **133/133**)

- **3-layer CSSOM/SPA performance overhaul (`-36%` to `-76%` faster on heavy SPAs), one-command `diting setup` CLI & standard `wptreport.json` export (`v0.18.5`)**: eliminates three quadratic/cubic stylesheet scans in the hot SPA path — scales the `@font-face` rule cache `64 → 1024` with zero-copy `Cow` stripping and fast-exits when no unloaded faces exist; replaces per-element `@property` full-DOM cascades and `CSSTransition` flush sweeps with stylesheet-only `SheetPropsStamp` caching, direct `LayoutStyleHost` fast paths, shared document `baseRegSnap`, and `O(1)` zero-duration exits (splitting `anim_trans_flush.rs`); and replaces unconditional JS `styleSheets/cssRules` crawls in `offsetParent`, fixed-containing-block, and smooth-scroll checks with direct native `LayoutStyleHost` lookups — cutting heavy SPA latency by **36%–76%** (`primevue.org/virtualscroller/` `45s timeout → 10.3–11.7s`, `videojs.com` `39.0s → 9.3s`, `vant` `34.6s → 11.0s`, `falabella` `39.2s → 15.3s`, zero watchdog fires, zero regressions across 675 CSS/CSSOM-View WPT cases); adds `diting setup <client>` (`--list` / `--dry-run` / `--print`) to wire `diting mcp` into 7 MCP clients (Claude Code, Claude Desktop, Cursor, OpenCode, Windsurf, VS Code, Codex CLI) in one command; and adds standard `wpt.fyi` / `wptrunner` `--wptreport` JSON export to `tools/diting-wpt-runner` alongside the downloadable 47-suite `v0.18.4` report (`10,167` tests)
- **`88.02%` WPT Tier-A (`+486` cases, `-19.7%` faster), Round 3 full-codebase hardening (50/50 Waves Q–T) & SVG `<img>` rasterization (`v0.18.4`)**: jumps to **8,949 / 10,167 (`88.02%`)** cases and **99.33%** subtests across 47 upstream WPT suites (**9 suites at 100%** incl. `url` 79/79, **29 suites ≥ 90%**, **37 suites ≥ 80%**) while cutting full-suite runtime by **-19.7%** (`23m12s → 18m38s`); closes all 11 P0 UB/sandbox/DoS findings (dedicated `NodeList` V8 internal-field count, `v8::Private` `swCspMeta`/`BroadcastChannel`, 3 cross-origin/sandbox `<iframe>` escape closures, safe HTTP/1.1 lenient parser with zero `unsafe HeaderValue`, `foreground::drain` watchdog sentinel, UTF-8-safe `Server-Timing`/`::first-letter`, and bounded SVG `<use>`/depth & CSS `unit_cycles`/`rewrite_host_has`/`light-dark()` recursion guards); resolves all 24 P1 isolation, concurrency, observer, extraction, and single-stack findings (private CSP flags, per-hop ESM CORS/CSP, fail-closed `DeferredDns` SSRF guard, global `AtomicU64` anonymous origin partitions, `SharedWorker` pre-reconnect CSP & dedup, `IntersectionObserver`/`ResizeObserver` reuse, `CSSStyleDeclaration.item()` prototype preservation, streaming `O(N)` XHR accumulation, and converged single-stack parsers); lands all 15 P2 hardening & structural improvements (symlink-safe `diting_download` MCP tool, blank-popup & persisted-SW CSP inheritance, worker redirect `worker-src`, `flow http` failover deadline reset, post-SPA `/fetch` `tables: true`, 32 MiB binary body idle trim, RAII `IN_SCRIPT_TT_REWRITE`, Watchdog `tc_reset_safe!`, DOM-order & matrix-inverted SVG hit-testing, `O(1)` inline run-wrapper unwrapping, 10 hotspot files split under 1,252 prod lines + native Rust CDP `popup_opener`, and full feature-matrix CI gates); and adds SVG/`data:` `<img>` rasterization plus authored transparent/borderless input rendering
- **Large ES module graphs, CDN `Origin` CORS, `disable_css`/`wait_ms` & iframe HTML fidelity (`v0.18.3`)**: lifts the ES module loader in-flight cap (`64 → 1024`, semaphore-paced to 24 active wire fetches) so large Vite/Nuxt/Astro route bundles never fail with `Too many concurrent in-flight module fetches`; forwards the document origin as `initiator_override` on cross-origin CDN module fetches and aligns dynamic `<link rel="modulepreload">` to Fetch CORS mode (`"cors"`/`"same-origin"`), unblocking cross-origin CDN SPA module graphs; scales default `script_deadline_ms` adaptively with the navigation budget (`6s–14s`) and honors explicit `wait_ms` on `domcontentloaded`/`load`; adds `disable_css` and `wait_ms` to `/fetch` and `diting_fetch` MCP (skipping stylesheet downloads while firing `load` events so CSS chunk promises never stall, cutting LexBench Web Fetch v5.0.0 timeouts by 67% `12 → 4` and cutting article/challenge latency by 37%–61%); and emits escaped `srcdoc` plus nested-safe flattened iframe fallback bodies in `format="html"` so DOM walkers and HTML5 consumers both observe inline frame content
- **Multi-session `SharedIsolate` isolation, 100× faster CSSOM custom-property enumeration & Flow engine reliability (`v0.18.2`)**: caches `getComputedStyle()` custom-property key enumeration per DOM mutation epoch (`O(N²)` → `O(N)`, 104×–125× faster on `:root`-heavy SPAs like Pinduoduo merchant login with 1,831 custom properties); fixes cross-context `SharedIsolate` leakage across both native WebIDL microtask enqueue/checkpoints (7 sites + `EventTarget.dispatchEvent`) and isolate-wide V8 `foreground::drain` (`FinalizationRegistry` / async Wasm tasks now drain outside sibling `ActiveRealmGuard`, eliminating concurrent `TypeError: Illegal invocation` storms across shared-isolate sessions); executes `wait(predicate)` via host-compiled IIFE so strict-CSP sites (`x.com`, `youtube.com`) no longer hit `EvalError`; and wires `op: "http"` flow steps into `diting_net::hedge` dynamic auto-proxy racing/failover (matching `/fetch`)
- **Phase 12 WPT compatibility breakthrough (`83.24%` / `8,463 / 10,167`) & short-page main-content extraction (`v0.18.1`)**: advances the 47-suite official upstream WPT Tier-A scorecard to **83.24%** cases (**+207** vs. `v0.16.0`, **+338** vs. `v0.18.0`, **+4,001** vs. baseline), **99.08%** subtests (`1,455,395 / 1,468,962`), **80.89%** non-`encoding` 46 suites, **8 suites at 100%** (`compression` 38/38 & `fetch/data-urls` 5/5 join the 100% tier), **16 suites ≥ 90%** (`IndexedDB` 92.6%, `webmessaging` 92.3%, `cors` 92.0%, `xhr` 91.7%), and **29 suites ≥ 80%** (`content-security-policy` 85.1% [+40], `dom` 83.3% [+28], `css/selectors` 83.2%, `workers` 89.8% [+10], `domparsing` 60.8% [+15], `cookies` 63.1% [+12]); implements strict XML fragment parsing (`innerHTML`/`createContextualFragment`), cross-realm `Proxy.revocable` / `EventTarget` / `NodeIterator` / `window.event` fidelity, unified `DomTree::effective_nonce` resolution after HTML §2.6.9 nonce hiding across all stylesheet/script CSP paths, and short-page landmark boilerplate pruning (stripping `<header><nav>`/`<footer>` chrome on short article pages while protecting CTA rows and block card links)
- **Real per-iframe `v8::Context` realms, Waves A–P single-stack hardening & real-web SPA parity (`v0.18.0`)**: replaces `with(__scope)` hoisting with genuine per-iframe child `v8::Context` realms (isolated CSP, globals, and automatic teardown); completes 16-wave security, memory-safety, and single-stack consolidation (Fast API/V8 FFI/RefCell borrow gate, CDP/iframe/worker/SSRF isolation, converged V8/ESM/Worker/HTTP/PDF/Screenshot stacks, `GOD_FILE_GRANDFATHER` & `R1B_EXCEPTIONS` zeroed, Windows `current_rss_bytes`); fixes real-world micro-frontend & SPA parity — `iframe`/`DOMParser` `replaceChild` & real `DocumentType`, 345 WebIDL interfaces / 1,939 non-constructible methods stripped of bogus `.prototype` (fixing Proxy sandbox `Illegal invocation` on Xiaohongshu `ark`), WAAPI `getComputedStyle().transform` `matrix(...)` + `currentcolor` recursion + `cubic-bezier` bisection parity (100% SHA-256 `x-client-transaction-id` parity on X `x-web`), `<link rel="modulepreload">` zero-abort handoff & UTF-8 BOM-only decode for dynamic `<script type="module">` bootloaders, and per-session 8 MiB `HttpCache` for interactive account/anonymous sessions
- **Architecture hardening Waves 1–3C, HTTP nav drain, cross-domain iframe SSO & static `x86_64-unknown-linux-musl` (`v0.17.1`)**: eliminates Worker stack/heap crashes and UTF-8 slicing panics; isolates `SharedIsolate` zombie attribution, DNS (`DNS_RUNTIME`), sync XHR, account/WebDriver `localStorage`/`IndexedDB`, and anonymous Cookie Jars; moves timers/macrotasks to a native Rust `BinaryHeap` kernel with `O(ready)` `OpDriver` and `Weak` detached DOM wrappers; bounds disk/memory caches (`cache.db` incremental vacuum + `localStorage` pruning); caches CDP `node_dom.js`/`AX_JS` per realm, pipelines CSS `@import` expansion, reuses `SolvedGeometry` across paint-only pseudo-state flips via `structure_epoch`, and lifts the iframe 128-key hoisting cap to 4,096; drains pending HTTP session navigations around `/eval` (no bare HTTP 400 during form-submit redirects), fixes Chrome iframe `Sec-Fetch-Site`/redirect SSO headers, and ships a 100% static zero-dependency `x86_64-unknown-linux-musl` binary alongside the other 4 release targets
- **Native V8 kernel overhaul & 24/7 multi-session production hardening (`v0.17.0`)**: un-inverts the engine into pure-V8 `diting_runtime` + native `diting_webidl` with InternalField DOM wrappers, `NativeArena<T>` + `v8::Private` slots (retiring WeakMaps, `_nid`/`_domRaw` multiplexers, and embedded JS glue), zero-JSON WebIDL ops, a converged 39-method `LayoutStyleHost`, and house `unsafe` cut `260 → 93` (100% `SAFETY`-documented); adds monotonic session ID watermarks across restarts, per-Tokio-runtime HTTP/2 pool isolation (eliminating cross-worker stalls on multi-session workloads), lossless `__Host-`/`host_only` cookie & pre-script Web Storage revival, atomic single-RPC native persistence with concurrent shutdown flushes, and unlimited default self-hosted session/domain budgets (`DITING_SESSION_PAGE_LIMIT=0`, `DITING_DOMAIN_RATE_PER_MIN=0`, both opt-in)

  ![Diting v0.17.0 native V8 kernel overhaul Release benchmarks and 32/32 debt zero-out ledger: getComputedStyle 12.99x, DOM 1500 6.56x, TreeWalker 5.40x, 600-control /state 5.15x, XPath 4.82x, 3 real SPAs CPU -53.5% / wall -46.4%; 56→0 JS blobs, 125→0 WeakMaps, 104→0 JSON ops, 260→93 house unsafe.](web/charts/fig7-v0170-kernel-overhaul-en.png)
- **5.4× – 7.6× faster** to agent-usable text than headless Chrome (internal benchmark, same 20 pages, same network: p50 532 ms vs 4,053 ms on a good network; 2,192 ms vs 11,854 ms on a slow network)
- **7.1–7.2 MB cold-start physical footprint (11.8–11.9 MB RSS, 12 threads) and +3.74–5.00 MB marginal per concurrent V8 session (`v0.16.3`)**: with V8 pointer compression (`v8_enable_pointer_compression`), `mimalloc` (`v2+override` on macOS / `v3` on Linux & Windows), empty-pseudo & lazy-paint layout elision, single-thread watchdog scheduler, and `1 Isolate → N Contexts` pooling (`DITING_CONTEXTS_PER_ISOLATE=4` default / `8` high-density), **10 concurrent V8 sessions fit in 67.5 MB (`K=4`) / 56.2 MB (`K=8`)** physical footprint (`+5.00 MB` / `+3.74 MB` per added session), closing all 10 reclaims back to **14.9–15.3 MB (-92.7%)**, and a full 3,077-node GitHub SPA loads at **84.9 MB** (Peak `111.8 MB`) and reclaims flat to **22.8–25.0 MB** across 4 sequential heavy SPAs (vs. Lightpanda 1.0.9's **51.1–60.3 MB** post-close and Chrome's ~2 GB **per page**)
- **Real-web heavy SPA stability, fast DCL navigation & pure-Rust video metadata (`v0.16.2`)**: eliminates `IntersectionObserver` microtask livelock and `var()` selector thrash on heavy SPAs (**3×–10× faster** on `bilibili.com`/`qq.com`/`163.com`/`zhihu.com` with 0 watchdog hangs), adds `wait_until` (`domcontentloaded` / `load` / `networkidle`) to session & flow navigation, unifies `DITING_PROXY` + standard `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` routing, types `/fetch` transport errors as HTTP `502`/`504` (`error_kind`), and parses MP4/MOV/WebM container metadata natively in Rust for `HTMLVideoElement`/`HTMLAudioElement` (`blob:`/`data:`/`<source>`, `TimeRanges`, and `seeking`/`seeked`)
- **92.0% fewer model context tokens** than CDP Screenshot + DOM loops across multi-step extraction, form, XHR, WebMCP, and flow tasks
- **Zero hard failures** where Chrome's dump-DOM produced nothing

</details>

| Memory Footprint (`v0.16.3`, macOS `vmmap` PhysFP / RSS, release binary, `DITING_EPHEMERAL=1`) | Before (`v0.16.0`) | `v0.16.3` (`K=4` default) | `v0.16.3` (`K=8` high-density) | Delta |
| --- | ---: | ---: | ---: | --- |
| **Cold start (0 sessions)** | 32.5 MB (58.3 MB RSS) | **7.2 MB** (11.9 MB RSS, 12T) | **7.1 MB** (11.8 MB RSS, 12T) | **-78.0% PhysFP** |
| **3 concurrent V8 sessions** | 47.5 MB (20T, post-Batch 1) | **29.3 MB** (18T) | **29.3 MB** (18T) | **-38.3%** |
| **5 concurrent V8 sessions** | 70.5 MB (22T, post-Batch 1) | **42.9 MB** (19T) | **33.3 MB** (18T) | **-39.1% / -52.8%** |
| **10 concurrent V8 sessions** | 125.0 MB (164.1 MB RSS, 26T) | **67.5 MB** (117.9 MB RSS, 20T) | **56.2 MB** (104.6 MB RSS, 19T) | **-46.0% / -55.0%** |
| **Marginal cost per session (1 → 10)** | +11.0 MB / session | **+5.00 MB / session** | **+3.74 MB / session** | **2.2× – 2.9× denser** |
| **After closing all 10 sessions** | 203.9 MB (`v0.16.0`) | **14.9 MB** (16T) | **15.3 MB** (16T) | **-92.7% / -92.5%** |
| **Full Heavy GitHub SPA (3,077–3,186 nodes)** | ~218 MB (`201.2 MB` pre-M1–M4) | **84.9 MB** → **23.7 MB** closed (Peak 111.8 MB) | **90.3 MB** → **22.8 MB** closed (Peak 116.3 MB) | **-61.1% live / -57.8% vs `v0.16.2`** |

*Real-SPA self-test vs. Lightpanda `1.0.9` (same Apple Silicon host & network, sequential `open → load → close`, macOS `vmmap` PhysFP; note Lightpanda has no CSS/layout/paint/screenshot engine and allows 1 BrowserContext, while Diting runs full CSS/layout/CPU-paint + 10 isolated contexts):*

| Real-Web Heavy SPA (sequential, `K=4`) | Diting `v0.16.3` Live / Time / DOM | Diting Closed PhysFP | Lightpanda `1.0.9` Live / Time / DOM | Lightpanda Closed PhysFP |
| --- | ---: | ---: | ---: | ---: |
| `github.com/yinnho/diting` | **84.9 MB** · 12.65s · 3,077 nodes | **23.7 MB** | 60.3 MB · 4.36s · 3,059 nodes | 38.7 MB |
| `bilibili.com` | **75.8 MB** · **2.78s** · **1,443 nodes** | **23.6 MB** | 63.5 MB · 10.12s (`3.6×` slower) · 624 nodes | 57.6 MB |
| `zhihu.com` | **117.6 MB** · **3.35s** · 236 nodes | **24.8 MB** | 94.4 MB · 5.80s (`1.7×` slower) · 229 nodes | 60.3 MB |
| `juejin.cn` | **81.2 MB** · **2.52s** · **605 nodes** | **25.0 MB** | 52.9 MB · 13.23s (`5.3×` slower) · 8 nodes (blank) | 51.1 MB |

*Set `DITING_CONTEXTS_PER_ISOLATE=1` to force strict 1:1 Isolate-per-session isolation, or `8` for higher multi-tab density; each pooled context retains an isolated `globalThis`, `document`, storage, and explicit `v8::MicrotaskQueue`.*

<p align="center">
  <img src="web/charts/fig12-agent-browser-scorecard-en.png" width="840" alt="Self-Hosted Agent Browser Scorecard: 6 engines (Diting v0.18, Crawl4AI, Lightpanda, Chrome/Playwright, Firecrawl, Browser Use) across Cold RAM, Multi-Tab Density, Token Savings, Web Compat, Deploy Size, and Built-in Agent Stack. Diting leads 5/6 dimensions (11.8 MB cold RSS, +3.7 MB/tab, -92% tokens, 99.9% Lexbench, 114 MB single binary, 5-in-1 protocols).">
</p>

An agent's total cost is information-engine efficiency × model efficiency. This is the engine half.

## AI Agent E2E & WebMCP benchmarks (`v0.15.0`, reproducible)

Reproduce locally in under 5 seconds with zero npm dependencies (`node bench/agent-e2e/run_agent_bench.mjs --suite core` and `node examples/webmcp-demo/benchmark_vs_dom.mjs --rounds 5`):

| 4-Metric Agent E2E Suite (10 Multi-Step Tasks) | Diting Native Primitives | CDP Screenshot + DOM Loop | Engine-Layer Delta |
| --- | ---: | ---: | --- |
| **1. Task Completion Rate** | **10 / 10 (100%)** | 10 / 10 (100%) | Parity (0 hard failures) |
| **2. Engine E2E Latency (`p50` / Total)** | **88.9 ms / 850.3 ms** | 186.8 ms / 1,661.7 ms | **1.95× faster** (before multi-turn LLM vision inference) |
| **3. Resident Memory (Cold / Peak RSS)** | **43.5 MB / 101.9 MB** | 43.5 MB / 114.6 MB | Single binary (vs. Headless Chrome ~2 GB/tab) |
| **4. LLM Context Tokens (10 Tasks)** | **1,517 tok** | 18,907 tok | **-92.0% (`12.5× leaner`)** |

- **10 Online-Mind2Web-style tasks (`bench/agent-e2e/`)**: covers static tier-0 extraction (`1.9 ms`), hydrated SPA extraction, multi-filter catalog pagination, stateful login cookie persistence, multi-control flight booking (`<select>` + text + submit), async XHR `net-watch` ticket capture, nested `<iframe>` extraction, 80-row ledger aggregation, typed WebMCP procurement, and **0-token** `/flow/run` replay (`67.7 ms`). Add `--chrome /path/to/chrome` or `--suite live` to compare against a local Chromium binary or 10 live public sites.
- **Native WebMCP A/B demo (`examples/webmcp-demo/`)**: completing a two-stage enterprise GPU search + purchase order drops from **14 round-trips / 3 screenshots / 274.3 KB / 3,551 tokens** (`309.4 ms` p50) to **3 round-trips / 0 screenshots / 1.8 KB / 470 tokens** (`208.8 ms` p50, **`-86.8%` tokens**), and includes a zero-dependency standard MCP JSON-RPC 2.0 stdio bridge (`mcp_server.mjs`).

<p align="center">
  <img src="web/charts/fig10-token-cost-lollipop-en.png" width="760" alt="The same 10 agent tasks cost 1,560 or 18,918 tokens: per-task comparison of Diting native primitives vs. Chrome 159 / Lightpanda CDP screenshot+DOM loops (10/10 pass, 12.1x fewer tokens, 1.23s vs 2.05s, Lightpanda fails nested iframe).">
</p>

## Ecosystem compatibility (Lexbench 0.4.2)

Measured on the full 1,928-task [Lexbench-Headless-Browser](https://github.com/lexmount/Lexbench-Headless-Browser) (`0.4.2`) suite spanning raw CDP, WebDriver Classic, 14 pinned L1 driver/tool suites (Playwright, Puppeteer, Selenium, chromedp, rod, chromiumoxide, Ferrum, pydoll, cdp-use, Stagehand, Chrome DevTools MCP, chrome-remote-interface, agent-browser, agent-browser scenarios), and 3 L2 web-platform suites (188 semantic checks):

| Engine | Version | Passed / Total | Pass rate | Source |
| --- | --- | ---: | ---: | --- |
| [Chrome for Testing](https://googlechromelabs.github.io/chrome-for-testing/) | 155.0.8059.79 | 1,928 / 1,928 | 100.00% | Lexbench official table, k=3 (October 2026) |
| [Moli](https://github.com/lexmount/moli) | 1.1.28 | 1,928 / 1,928 | 100.00% | Lexbench official table, k=3 (November 2026 run) |
| **Diting** | **0.12.1 (`dab532f4`)** | **1,926 / 1,928** | **99.90%** | **Self-test, single run k=1, not on the official table** |
| [Lightpanda](https://github.com/lightpanda-io/browser) | 1.0.1 | 1,569 / 1,928 | 81.38% | Lexbench official table, k=3 (October 2026) |
| [Obscura](https://github.com/h4ckf0r0day/obscura) | 0.2.4 | 1,161 / 1,928 | 60.22% | Lexbench official table, k=3 (October 2026) |

<p align="center">
  <img src="web/charts/fig11-compat-vs-memory-pareto-en.png" width="840" alt="Web & Driver Compatibility (Lexbench 0.4.2: Chrome 100%, Moli 100%, Diting 99.9% with zero Chromium, Lightpanda 81.4%, Obscura 60.2%) vs. Resident Memory Footprint Pareto Frontier: Diting sits alone in the top-left sweet spot with 70x less cold RAM (11.8 MB vs 823 MB) at 99.9% Chromium parity.">
</p>

- **17 / 18 subsets at 100.00%**: all 14 external L1 driver/tool suites (`l1.playwright` 142/142, `l1.puppeteer` 143/143, `l1.selenium` 87/87, `l1.agent_browser_tool` 78/78, `l1.chrome_devtools_mcp` 90/90, `l1.chromedp`/`rod`/`chromiumoxide`/`ferrum`/`pydoll`/`cdp_use`/`stagehand`/`chrome_remote_interface` 92/92 each, `l1.agent_browser_scenarios`) plus all 3 L2 web-platform suites `l2.web_platform`, `l2.playwright`, and `l2.puppeteer` (`188 / 188`).
- **`l1.raw_cdp`: 373 / 375 (99.47%)** with native V8 Inspector (`Debugger.*` 26/26, `Profiler.*` 11/11, `Tracing.*` 3/3) and native Service Worker runtime (`FetchEvent` interception + `Network.setBypassServiceWorker`).
- **Only 2 remaining tasks**: both require `Browser.getVersion().product` to contain `"Chrome"` (Diting honestly reports `diting/<version>`).
- *Methodology*: competitor figures are from Lexbench's current official `0.4.2` table, where a task passes only when all three attempts pass (`k=3`). Moli 1.1.28 is the November 2026 run (`serve --realtime`); Chrome for Testing, Lightpanda, and Obscura are the October results from `four_engine_full_20261016b`. Diting was measured in a single full run (`diting_dab532f4_full1928`, `seed=official20260709`, `--score-mode independent`, `k=1`, 3m17s, re-verified through `v0.15.0`) with `cargo build --release -p diting-browser --features screenshot`. Diting's run count and test environment differ from the official `k=3` runs, and Diting is not on the official table, so this table is **not an official ranking**.
- *Older figure*: Lexbench's October report listed Moli 1.1.17 at 1,795 / 1,928 (93.10%). That result has been superseded by Moli 1.1.28 (100.00%) and is not the current comparison.

## Web platform, multi-Isolate Workers, WebMCP & extraction

- **Official upstream `web-platform-tests` Tier-A 47-suite core pack (`@ 632168c802`, `10,229` executable testharness cases — a 47-suite core web-platform subset, not the full multi-ten-thousand-file upstream WPT; auto-discovered via [`tools/diting-wpt-runner/`](tools/diting-wpt-runner/) `--upstream-wpt`, full 47-suite breakdown in [`tools/diting-wpt-runner/SCORECARD.md`](tools/diting-wpt-runner/SCORECARD.md))**: **`9,671 / 10,229` cases (`94.54%`)** and **`1,465,716 / 1,471,935` subtests (`99.58%`)** in a single unadjusted **`9m30s`** (`570.13s`) run on `v0.22.0` (`6e5c2ca0` with follow-up fix `22e718f2` clearing `HTMLCollection-as-prototype.html` [`dom/collections/` `12/12 = 100%`], Rust 1.101.0 + V8 15.8 + BoringSSL; up **`+1`** vs. `v0.21.0`, **`+70`** vs. `v0.20.0`, **`+277`** vs. `v0.19.0`, **`+722`** vs. `v0.18.4`, **`+1,208`** vs. `v0.18.1`, and **`+5,209`** vs. baseline; excluding `encoding`, **`8,367 / 8,916` cases = `93.84%`** and **`314,078 / 320,097` subtests = `98.12%`** across the other 46 suites) — **10 suites at 100.0%** in the unadjusted run (`WebCryptoAPI` 338/338 on BoringSSL · 70,992/70,992 subtests, `url` 79/79, `user-timing` 59/59, `compression` 38/38, `html/webappapis/timers` 29/29, `cors` 25/25, `urlpattern` 11/11, `fetch/data-urls` 5/5, `structured-clone` 3/3, `atob` 2/2), **36 suites ≥ 90%** (`workers` 99.6%, `webmessaging` 99.4%, `streams` 99.4%, `encoding` 99.3%, `css/cssom` 99.3%, `xhr` 98.9%, `webmcp` 98.8%, `trusted-types` 98.8%, `IndexedDB` 98.7%, `webstorage` 98.2%, `eventsource` 98.1%, `content-security-policy` 97.7%, `css/selectors` 97.7%, `websockets` 97.5%, `resize-observer` 97.3%, `FileAPI` 97.3%, `fetch/api` 96.7%, `domxpath` 96.6%, `css/cssom-view` 95.4%, `resource-timing` 94.1% [+1], `css/css-properties-values-api` 93.5%, `intersection-observer` 93.4%, `selection` 91.1%, `cookies` 90.8%, `css/css-variables` 90.8%, `hr-time` 90.5%), and **43 suites ≥ 80%** (`dom` 89.1%, `subresource-integrity` 87.8%, `html/semantics/interactive-elements` 87.5%, `html/semantics/tabular-data` 87.5%, `html/semantics/scripting-1` 87.4%, `html/semantics/forms` 84.2%, `performance-timeline` 81.2%; plus `domparsing` 76.8% and `html/dom` 68.7%).

  ![Diting v0.22.0 progress on 47 curated Tier-A official upstream WPT suites (10,229 executable testharness cases @ 632168c802, not the full upstream WPT repo): 43.97% (4,462/10,147) to 94.54% (9,671/10,229, +5,209 vs baseline / +70 vs v0.20.0) and 99.58% subtests (1,465,716/1,471,935) in 9m30s; 10 suites at 100% incl. WebCryptoAPI 338/338 on BoringSSL, 36 suites >= 90%, 43 suites >= 80%; non-encoding 46 suites 42.98% to 93.84%; plus 97.6% W3C WebDriver BiDi #1 globally. Diting's own single-run progress; not a competitor ranking.](web/charts/fig4-wpt-tier-a-evolution-en.png)

  ![Diting v0.22.0 Four-Front Ceiling Gains: W3C WebDriver BiDi 93.0% to 97.6% (#1 globally ahead of Chrome 159 96.0% and Firefox 162 95.6%), WebMainBench 75.28 to 81.82 self-run (vs Moli 55.53 and Chromium 156 49.86), Speedometer 3.1 2.49 to 3.05 at 723.7 MB Peak RSS (<50% of headless Chrome's 1,548.3 MB), and BoringSSL crypto consolidation trimming Cargo.lock from 458 to 413 crates (19 RustCrypto crates retired, WebCryptoAPI 338/338 100%).](web/charts/fig14-wpt-v0220-gains-en.png)

  ![Complete 47-Suite Upstream WPT Scorecard for Diting v0.22.0 (22e718f2 · Rust 1.101.0 · V8 15.8 · BoringSSL) across 8 web-platform capability domains: 9,671 / 10,229 cases (94.54%), 99.58% subtests, 10 suites at 100%, 36 suites >= 90%, 43 suites >= 80%, 9m30s runtime.](web/charts/fig13-wpt-47-suites-scorecard-en.png)
- **Official upstream `web-platform-tests` 18-suite baseline (`@ 645ac95d20`, `--upstream-wpt`)**: **867 / 870 cases (99.66%)** and **65,660 / 65,664 subtests (99.99%)** — matching **100.00% of real Chrome 157's 867-case ceiling** on this checkout — with **17 / 18 suites at 100.00% cases and 100.00% subtests** (`WebCryptoAPI` 183/183 · 53,727/53,727 subtests, `html/semantics/forms` 118/118 · 1,385/1,385, `dom` 80/80 · 6,994/6,994, `webmcp` 69/69 · 152/152, `fetch/api` 58/58 · 1,051/1,051, `FileAPI` 49/49 · 806/806, `url` 34/34 · 440/440, `xhr` 28/28 · 99/99, `html/webappapis/timers` 20/20 · 26/26, `webstorage` 18/18 · 130/130, `webmessaging` 12/12 · 30/30, `hr-time` 11/11 · 36/36, `html/semantics/scripting-1` 6/6, `css/css-properties-values-api` 4/4 · 45/45, `intersection-observer` 3/3 · 15/15, `content-security-policy` 1/1, `resource-timing` 1/1; `workers` 172/175 · 716/720, where the sole 3 remaining cases also fail in Chrome 157).
- **Multi-Isolate preemptible Web Workers (`v0.15.0`)**: lazy dedicated OS thread + independent snapshot-restored `v8::Isolate` per `new Worker(...)` (zero Worker threads or Isolates spawned on static or non-Worker pages: **23.38 MB** `/health` cold RSS, **26.18 MB** `phys_footprint`), true preemptive `Worker.prototype.terminate()` (`<= 5 ms`, `Worker_terminate_event_queue.htm` passing), cross-Isolate `MessageChannel` / `BroadcastChannel` / `ArrayBuffer` transfer, and multi-Isolate CDP `Tracing` V8 CPU profiler & `Runtime.terminateExecution` support.
- **`moli-wpt-compat` fixture suite (1,311 cases: 866 upstream + 445 ported)**: **1,281 / 1,311 (97.71%)** (**139,123 / 139,200 subtests, 99.94%**) at the 60s cap, with **34 core sub-suites at 100%** and zero regressions vs. `v0.14.0`.

  ![Diting's own pass rate on the moli-wpt-compat 1,311-fixture set (not the full upstream WPT) from Wave 7C to Wave 7G / v0.13.0: 68.57% to 97.48% at the default 15s cap, 97.64% at the 60s cap. Diting only; no comparable competitor results on this fixture set.](web/charts/fig2-wpt-compat-evolution-en.png)
- **Native WebMCP (enabled by default)**: imperative API (`document.modelContext`), zero-touch declarative HTML form tools (`<form toolname=...>`, `SubmitEvent.agentInvoked` / `respondWith()`, `:tool-form-active` / `:tool-submit-active`), and the CDP `WebMCP` domain (`enable`, `disable`, `invokeTool`, `cancelInvocation`, lifecycle events) — **69 / 71 (97.18%)** at 15s cap and **71 / 71 (100%)** at 60s cap (live demo in [`examples/webmcp-demo/`](examples/webmcp-demo/)).
- **CDP smoke (`final12_cdp_smoke_65`)**: **62 / 62 (100.0%)** runnable engine groups passing (65 total groups minus 3 intentional security/policy differences, including full `scrollbar-visibility` parity), 0 panics; 6 core groups at **269 / 269 (100%)**.
- **Independent third-party WebStone benchmarks (`v0.18.2`, maintainer-verified)**:
  - **WebMainBench (545 frozen pages, [`webstone-site#56`](https://github.com/lexmount/webstone-site/pull/56#issuecomment-7979093738))**: **#1 of 6 browsers** at **67.53 overall** (Text `60.33`, Code `91.13`, Formulas `86.70`, Table content `55.79`, Table structure `43.70`) and **103 ms** p50 — beating Moli 1.1.31 (`55.53`, `450 ms` p50), Chromium 156 (`49.86`, `1,463 ms` p50), Lightpanda 1.0.6 (`47.27`, `378 ms` p50), Kitesurf Beta (`46.19`, `580 ms` p50), and Obscura 0.2.8 (`39.04`, `452 ms` p50). *(Earlier upstream `opendatalab/WebMainBench#78` PR also merged `DitingExtractor`.)*
  - **LexBench Web Fetch (532 live tasks, [live leaderboard](https://webstone.lexmount.io/?track=webfetch) · [`webstone#515`](https://github.com/lexmount/webstone/pull/515))**: **#1 of all 6 local configurations** at **69.2% Full content** and **83.3% Main content** (measured on `v0.18.2`, prior to `v0.18.5`/`v0.19.0` upgrades).
- **Idle CPU**: **0.00%** with 0–1 idle sessions and **0.25%** with 5 idle sessions (no periodic idle V8 GC spin).

## What it does

- **Full web engine, no Chromium** — V8 + an owned Rust HTTP/CSS/layout/paint stack in one binary. Screenshots and rendering are built in; there is nothing to download and nothing to sandbox. Drove the most popular Chrome-based agent browser for a day and wrote down the difference first-hand: [WHY-NO-CHROMIUM.md](WHY-NO-CHROMIUM.md) — 2.4× faster cold start, one dependency instead of a second browser, flat memory curve, receipts per response
- **Real TLS fingerprints** — production-grade impersonation that passes edge checks where fingerprint-less engines eat 403s; CAPTCHA and challenge pages are detected, waited on, and reported instead of handed over as content
- **Stateful sessions** — login state injects, exports, and survives restarts. The same session id comes back logged in
- **Tiered rendering & token-saving extraction** — static pages answer in ~100 ms; V8 spins up only when a page actually needs JS. `/fetch` supports numbered-citation Markdown (`format: "citations"` / `reference_links: true` folding inline links into `[text][1]`), heading-aware RAG `chunks`, structured HTML `tables` JSON, and `exclude_selectors`
- **Drop-in Firecrawl v1/v2 compatibility** — self-hosted `/v1/scrape`, `/v1/search`, `/v1/map` (and `/v2/*` aliases) backed by built-in V8, 21-engine meta-search, and sitemap discovery: point existing Firecrawl SDK clients at Diting by changing only the base URL
- **Meta-search** — 21 native engines across 7 categories (including the Chinese web), merged and deduplicated; reads land with section-level snippets
- **Flows** — a multi-step interaction an agent figured out becomes a replayable JSON document: reruns cost zero model tokens
- **Documents & video** — deterministic markdown → HTML + diagrams, byte-identical by construction; page sets export to PDF / PPTX / DOCX and timeline MP4 video
- **Generative UI runtime** — render and run untrusted Agent-generated HTML/CSS/JS (apps, dashboards, forms, Canvas/Grid games) natively without Chromium: offline-sandboxed, path-jailed, 50 ms JS spin-killed, 48 MB heap-capped, dirty-rect rasterized, and 0% idle CPU
- **Out-of-process plugins** — optional local extensions (`~/.diting/plugins/<id>/plugin.json`, see [`PLUGIN_PROTOCOL.md`](PLUGIN_PROTOCOL.md) and [`examples/plugins/corp-kb/`](examples/plugins/corp-kb/)) add custom routes or additive private `search_providers` over loopback HTTP (`GET /plugins` reports `status`, `restart_count`, `last_exit_code`, and `last_error`; disable all via `DITING_NO_PLUGINS=1`) while keeping the core binary 100% self-contained
- **Receipts** — every fetch reports its tier, redirect trail, and content hash. Agents act on what actually happened
- **Local memory** — fetch/search cache (SQLite FTS5) with CJK matching, so re-reads don't re-pay

## Generative UI: Interactive Runtime for Agent-Generated HTML

AI agents increasingly emit interactive HTML/CSS/JS — dashboards, mini-apps, forms, and playable Canvas/Grid games — rather than static Markdown. Diting renders and runs untrusted Agent-generated HTML natively inside the same single Rust binary (`~11 MB` cold RSS, zero Chromium): clickable, scrollable, keyboard-playable, and strictly sandboxed.

| Measured Capability (`main`, release binary) | Result | Architecture |
| --- | ---: | --- |
| **Cold open** (`1080×2252` XRGB8888 SHM interactive app) | **65 ms** | Isolated `BrowserContext` + V8 + CSS/Layout/Paint |
| **Partial tap redraw** (`0.53%` of screen area) | **2 ms** | Dirty-rect & scroll-shift CPU rasterizer |
| **V8 infinite-loop kill** (`50 ms` interaction watchdog) | **52 ms** | Tiered watchdogs (vs. `10s+` fallback; `:8089` stays healthy) |
| **Idle CPU on static pages** | **0%** | Reactive `tokio::select!` event loop (zero idle spin) |
| **Memory & sandbox isolation** | **48 MB cap** | Per-surface strict V8 heap cap + offline sandbox + canonical `app_root` path jail |
| **Runtime footprint** | **~11 MB RSS** | Single Rust binary, zero Chromium |

Three generic protocol doors run on the same runtime:

1. **Self-Check Gate (`diting ui-check`)** — verify zero JS errors, non-blank rendered frames, and clickable DOM mutations as structured JSON before showing generated output to users:

```bash
diting ui-check examples/agent-ui/2048.html --width 420 --height 720 --tap 210,360 --out preview.png
```

2. **Instant Interactive Preview (`diting preview` & `POST /ui/session` → `/ui`)** — play and interact with Agent-generated HTML and games (mouse, touch, wheel, keyboard, live dirty-rect PNG stream over WebSocket) in any browser — try [`examples/agent-ui/snake.html`](examples/agent-ui/snake.html) and [`examples/agent-ui/2048.html`](examples/agent-ui/2048.html):

```bash
# One-command local interactive preview
diting preview examples/agent-ui/snake.html

# Or create a session on the running :8089 daemon → open http://127.0.0.1:8089/ui
curl -sS -X POST http://127.0.0.1:8089/ui/session \
  -H 'Content-Type: application/json' \
  -d '{"entry":"examples/agent-ui/2048.html","width":420,"height":720}'
```

3. **Native/Embedded UI Compositor (`diting --ui-compositor`)** — zero-copy UDS NDJSON + XRGB8888 POSIX shared-memory framebuffer, IME focus lifecycle (`ime_focus` / `ime_blur` / `text_input`), and generic tamper-proof `window.__ditingHost` + `preload_js` + `:root` theme variable sync for phones, desktops, terminals, or embedded hosts:

```bash
diting --ui-compositor /tmp/diting-ui.sock
# Send NDJSON `open` / `touch` / `text_input` / `theme_update` / `host_reply` over UDS;
# read XRGB8888 dirty-rect frames from POSIX SHM + `frame_ready`/`ime_focus`/`ime_blur`/`host_call` events
```

## Quick start

```bash
# One-line installer: macOS (Apple Silicon), Linux (x86_64 / arm64), Windows (git-bash)
curl -fsSL https://raw.githubusercontent.com/yinnho/diting/main/install.sh -o install.sh
less install.sh && sh install.sh

# Or build from source (full features)
cargo build --release -p diting-browser --features stealth,screenshot

diting &  # listening on 127.0.0.1:8089
curl http://127.0.0.1:8089/health          # → {"status":"ok","engine":"diting","rss_bytes":...}
curl -X POST http://127.0.0.1:8089/fetch -H 'Content-Type: application/json' -d '{"url":"https://example.com"}' | jq -r .content
curl -X POST http://127.0.0.1:8089/search -H 'Content-Type: application/json' -d '{"q":"rust browser engine"}' | jq '.results[:3]'
curl -X POST http://127.0.0.1:8089/session/create -H 'Content-Type: application/json' -d '{"url":"https://example.com"}'  # → session_id
curl -X POST http://127.0.0.1:8089/flow/run -H 'Content-Type: application/json' -d '{"flow":{"steps":[{"op":"navigate","args":{"url":"https://example.com"}},{"op":"eval","args":{"script":"document.title"},"save":"title"}]}}'  # 0 LLM tokens
diting mcp  # built-in MCP JSON-RPC 2.0 stdio server (16 tools: fetch, download, search, map, sessions, native WebMCP, flows)
node examples/webmcp-demo/mcp_server.mjs  # optional CDP-to-MCP dynamic page-tool bridge
```

### One-command MCP client setup (Claude Code / Cursor / OpenCode / Codex / Windsurf / VS Code / Claude Desktop)

No Node.js wrapper or separate HTTP daemon required — configure any supported client in one command (preserves existing servers & settings, supports `--dry-run`, `--print`, and `--local`):

```bash
diting setup --list         # inspect detected client config paths
diting setup claude-code    # writes ~/.claude.json (or ./.mcp.json with --local)
diting setup cursor         # writes ~/.cursor/mcp.json
diting setup opencode       # writes ~/.config/opencode/opencode.json (or ./opencode.json with --local)
diting setup codex          # updates ~/.codex/config.toml
diting setup windsurf       # writes ~/.codeium/windsurf/mcp_config.json
diting setup vscode         # writes ./.vscode/mcp.json
diting setup claude-desktop # writes OS Claude Desktop config
```

Or configure manually:

```json
{
  "mcpServers": {
    "diting": {
      "command": "diting",
      "args": ["mcp"]
    }
  }
}
```

For **[OpenCode](https://opencode.ai)** (`opencode.json` / `opencode.jsonc`):

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "diting": {
      "type": "local",
      "command": ["diting", "mcp"],
      "enabled": true
    }
  }
}
```

Built-in tools (`tools/list`, 16 tools): `diting_fetch`, `diting_download`, `diting_search`, `diting_map`, `diting_session_create`, `diting_session_navigate`, `diting_session_snapshot`, `diting_session_click`, `diting_session_input`, `diting_session_eval`, `diting_session_verdict`, `diting_session_close`, `diting_webmcp_list`, `diting_webmcp_call`, `diting_flow_run`, `diting_health`.

### Drop-in local Firecrawl v1/v2 ($0 API key — Dify / LangChain / CrewAI / Open-WebUI)

Start `diting` locally and point any Firecrawl SDK or workflow node at `http://127.0.0.1:8089` — `/v1/scrape`, `/v1/search`, `/v1/map` (and `/v2/*`) run directly on built-in V8 and 21-engine metasearch:

```bash
DITING_BIND=127.0.0.1:8089 diting &

# Dify / Open-WebUI / LangChain / CrewAI env vars:
export FIRECRAWL_API_URL=http://127.0.0.1:8089
export FIRECRAWL_API_KEY=local

# Direct HTTP or Firecrawl Python SDK (`FirecrawlApp(api_key="local", api_url="http://127.0.0.1:8089")`):
curl -sS -X POST http://127.0.0.1:8089/v1/scrape -H 'Content-Type: application/json' -d '{"url":"https://example.com","formats":["markdown"]}'
curl -sS -X POST http://127.0.0.1:8089/v1/search -H 'Content-Type: application/json' -d '{"query":"rust browser engine","limit":5}'
```

[![yinnho/diting MCP server](https://glama.ai/mcp/servers/yinnho/diting/badges/score.svg)](https://glama.ai/mcp/servers/yinnho/diting)

Playwright attaches over CDP on the same port (`v0.19.0`: WebStone Headless L2 `181/181`, L1 `raw_cdp` `374/375`, Playwright L1+L2 `133/133`).

```js
import { chromium } from "playwright";

const browser = await chromium.connectOverCDP("http://127.0.0.1:8089");
const context = browser.contexts()[0] ?? await browser.newContext();
const page = context.pages()[0] ?? await context.newPage();
await page.goto("https://example.com");
console.log(await page.evaluate(() => document.body.innerText));
await page.screenshot({ path: "page.png" });
await browser.close();
```

This slice is that path, plus `locator.click()`, `locator.fill()`, and `page.setContent()`. An off-screen target is scrolled into view. Several CDP clients can connect at once. Closing a connection closes the pages that connection opened.

The same `:8089` port also serves **W3C WebDriver Classic** and native **W3C WebDriver BiDi** (**97.6% / `5,539 / 5,674` passing across all 9 domains — #1 globally ahead of Chrome 159 `96.0%` & Firefox 162 `95.6%`**) — connect standalone over WebSocket at `ws://127.0.0.1:8089/session` or upgrade a Classic session via `POST /session` with `{"capabilities":{"alwaysMatch":{"webSocketUrl":true}}}` across all 9 BiDi domains (`errors`, `session`, `browser`, `browsingContext`, `script`, `log`, `network`, `storage`, `input`).

## Where it sits

Computer-use agents come in two layers: GUI-layer stacks drive a whole desktop; **engine-layer** browsers make the page itself the machine. Diting is the engine layer — DOM actions in, structured state out, one process per session instead of a VM. It is a real-time retrieval instrument, not a crawler: no link-following recursion, optional per-domain/session budgets (`DITING_DOMAIN_RATE_PER_MIN` / `DITING_SESSION_PAGE_LIMIT`), robots.txt opt-in.

Self-host under Apache-2.0 — a single local binary, zero external runtime dependencies.

## Documentation

- [Agent guide & route reference](SKILL.md) · [Plugin Protocol v1](PLUGIN_PROTOCOL.md) · [install for LLM agents](llms-install.md)
- [4-Metric Agent E2E Benchmark](bench/agent-e2e/README.md) · [Native WebMCP Live Demo](examples/webmcp-demo/README.md) · [Additive Search Plugin Example](examples/plugins/corp-kb/README.md)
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
