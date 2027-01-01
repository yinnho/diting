![Diting — Zero-Chromium Rust + V8 browser engine in one binary.](web/brand/social-preview-diting.png)

# Diting

English | [中文](README.zh-CN.md)

**A standalone Rust + V8 browser engine in one binary — zero Chromium, zero Docker.**

[![Release](https://img.shields.io/github/v/release/yinnho/diting)](https://github.com/yinnho/diting/releases/latest)
[![CI](https://github.com/yinnho/diting/actions/workflows/ci.yml/badge.svg)](https://github.com/yinnho/diting/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust 1.101 · Edition 2024](https://img.shields.io/badge/Rust-1.101_%C2%B7_Edition_2024-dea584?logo=rust&logoColor=white)](rust-toolchain.toml)
[![V8 15.8 · Chrome 158](https://img.shields.io/badge/V8-15.8_%C2%B7_Chrome_158-4285f4?logo=v8&logoColor=white)](crates/diting_runtime/Cargo.toml)

---

## Why Engineers Switch to Diting

| Dimension | **Diting** | Headless Chrome | Lightpanda |
| --- | --- | --- | --- |
| **Deployment** | **1 Rust binary** (`~138 MiB`, zero Chromium, zero Docker) | `400+ MB` browser + OS libs / Docker | 1 Zig binary |
| **Memory (cold / 10 V8 tabs)** | **7.1 MB** / **56.2 MB** (`+3.74 MB`/tab, **-96%**) | `~820 MB` / `~1.8+ GB` | No multi-context |
| **W3C WebDriver BiDi** (`wdspec`) | **97.6%** (`5,539 / 5,674`) — **#1 globally** | `96.0%` (Chrome 159) · `95.6%` (Firefox 162) | — |
| **WebMainBench** (545 pages) | **81.82** self-run (`v0.22.0`, `108 ms`) · **67.53** indep. (**#1**) | `49.86` (`1,463 ms` p50) | `47.27` (`378 ms` p50) |
| **Upstream WPT Tier-A** (47 suites) | **94.59%** (`9,676 / 10,229`, `99.58%` subtests, `9m16s`) | Reference engine | — |
| **Speedometer 3.1** (Apple Silicon) | **40.15** PGO 10-iter (**41.20** steady · **41.81** peak · **`13/20` suites > Chrome 159** · `606 MB` RSS; **35.61** plain release) | `39.10` (`1,548 MB` RSS) | — |
| **CSS / Layout / Paint / GPU / 3D** | Full CSS + Flexbox/Grid + PNG/PDF + **Metal/Vulkan/GLES/DX12 2D & WebGL2 3D** (`10.1 ms` 1080p blur; `60.2 FPS` Three.js 3D; 48 kHz Web Audio; native Vulkan on Pixel 5) | Full Blink + Skia | No CSS / layout / paint |
| **Agent Protocols (`:8089`)** | **REST · 16-tool MCP · Playwright CDP · BiDi · Firecrawl v1/v2 · WebMCP (`98.8%`)** | CDP + BiDi only | CDP only |

*Every figure distinguishes released builds (`v0.23.0` / `v0.22.0` / independent `v0.18.2` [WebStone](https://webstone.lexmount.io/?track=webfetch)) — full methodology and reproducible scripts in [BENCHMARKS.md](BENCHMARKS.md) and [CONFORMANCE.md](CONFORMANCE.md).*

<p align="center">
  <img src="web/charts/fig15-speedometer-v0230-en.png" width="840" alt="Diting v0.23.0 Speedometer 3.1 vs Chrome 159: 40.15 PGO (41.20 steady, 35.61 plain) overtaking Chrome 159 (39.10) on 13/20 suites (up to -43.4% on Editor-TipTap) at 606.3 MB RSS (-60.8% RAM vs Chrome's 1,548.3 MB), with 94.59% WPT Tier-A (0 regressions) and 97.6% W3C BiDi #1.">
</p>

<p align="center">
  <em>Watch the 45s narrated launch film: <a href="https://github.com/yinnho/diting/releases/download/v0.23.0/diting-v0230-launch-en.mp4">Diting v0.23.0 — The 40.15 Leap (1080p MP4)</a> · <a href="https://github.com/yinnho/diting/releases/tag/v0.23.0">v0.23.0 Release Notes &amp; 5-Platform Binaries</a></em>
</p>

---

## 30-Second Quick Start

```bash
brew install yinnho/tap/diting
# or 5-platform installer (or zero-install via `npx -y @yinnho/diting ...`):
curl -fsSL https://diting.aginx.net/install.sh -o install.sh && sh install.sh

# 1. Zero-server CLI (full V8 15.8 + Chrome TLS fingerprint + optional Metal/Vulkan GPU)
diting markdown example.com                                         # clean Agent Markdown (-92% tokens vs CDP)
diting extract example.com --spec '{"title":"h1","about":"p"}'      # structured JSON via CSS spec
diting screenshot example.com -o page.png --full-page               # PNG screenshot (or `pdf`)
diting search "rust browser engine" --limit 5                       # 21-engine meta-search

# 2. One-command MCP setup (zero Node.js, 16 built-in tools)
diting setup claude-code     # also: cursor, opencode, codex, windsurf, vscode, claude-desktop

# 3. Single-port daemon on :8089 (REST, CDP, WebDriver BiDi & Classic, Firecrawl v1/v2, WebMCP)
DITING_BIND=127.0.0.1:8089 diting serve
```

**One-click MCP:** [Cursor](https://cursor.com/en/install-mcp?name=diting&config=eyJjb21tYW5kIjoibnB4IiwiYXJncyI6WyIteSIsIkB5aW5uaG8vZGl0aW5nIiwibWNwIl19) · [VS Code](https://insiders.vscode.dev/redirect/mcp/install?name=diting&config=%7B%22name%22%3A%22diting%22%2C%22type%22%3A%22stdio%22%2C%22command%22%3A%22npx%22%2C%22args%22%3A%5B%22-y%22%2C%22%40yinnho%2Fditing%22%2C%22mcp%22%5D%7D) · Claude Code: `/plugin install diting --marketplace yinnho/diting`
**Live links:** [Homepage](https://diting.aginx.net/) · [Live 47-Suite WPT Scorecard](https://diting.aginx.net/wpt.html) · [Conformance](CONFORMANCE.md) · [Benchmarks](BENCHMARKS.md) · [Changelog](CHANGELOG.md)

---

## Architecture Highlights

- **Full web engine in Rust, zero Chromium** — custom HTTP/2 + BoringSSL TLS fingerprinting, HTML5 parser, CSSOM + Cascade, Flexbox/Grid layout, CPU + `wgpu` GPU 2D rasterizer, and embedded V8 15.8 with pointer compression and `mimalloc` ([WHY-NO-CHROMIUM.md](WHY-NO-CHROMIUM.md)).
- **Every automation & agent protocol on one port (`:8089`)** — REST, built-in 16-tool MCP stdio, drop-in Firecrawl v1/v2, Playwright CDP (`connectOverCDP`), W3C WebDriver Classic & BiDi (`97.6%` WPT), and native W3C WebMCP (`ToolManager`, `ToolSource.ready`, `ToolExecutionError`).
- **Token-lean extraction & 0-token Flows** — tiered static→V8 rendering, numbered citations (`format: "citations"`), RAG `chunks`, HTML `tables` JSON, SQLite FTS5 local cache, and deterministic JSON Flows (`/flow/run`) that replay multi-step agent tasks with zero LLM tokens (**-92.0% tokens** on 10-task E2E).
- **Hardware GPU 2D/3D, 48 kHz Web Audio & Sandboxed Generative UI** — run untrusted Agent-generated HTML/CSS/JS apps, Canvas 2D & WebGL2 3D games (`diting ui-check`, `diting preview`, `diting --ui-compositor`) with a 50 ms JS spin watchdog, 48 MB heap cap, 0% idle CPU, multi-touch (`touch.id` 0..9), 48 kHz Web Audio DSP, and hardware Metal/Vulkan/GLES/DX12 acceleration (including pure-Bionic ARM64 Vulkan builds for embedded/Linux phones).
- **Out-of-process plugins** — extend locally with custom routes or private `search_providers` over loopback HTTP ([`PLUGIN_PROTOCOL.md`](PLUGIN_PROTOCOL.md)).

<p align="center">
  <img src="web/charts/fig4-wpt-tier-a-evolution-en.png" width="840" alt="Diting v0.22.0 progress on 47 curated Tier-A official upstream WPT suites (10,229 cases @ 632168c802): 43.97% to 94.54% (9,671/10,229) and 99.58% subtests in 9m30s; 10 suites at 100%, 36 >= 90%, 43 >= 80%.">
</p>

*`v0.23.0` reaches `94.59%` (`9,676 / 10,229` cases, `99.58%` subtests, `9m16s`, `+5` over `v0.22.0`; SHA-256 `c8319c0d…eb29bb9`). Archived `wpt.fyi`-compatible `v0.22.0` report: [`wptreport-v0.22.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.22.0-tier-a-47-suites.json.gz).*

---

## Drop-in Integrations

### 1. MCP Clients (Claude Code, Cursor, OpenCode, Codex, Windsurf, VS Code, Claude Desktop)

```bash
diting setup claude-code    # writes ~/.claude.json (or ./.mcp.json with --local)
diting setup cursor         # writes ~/.cursor/mcp.json
diting setup --list         # inspect all detected client configs
```

<details>
<summary>Manual MCP config & 16 built-in tools</summary>

```json
{
  "mcpServers": {
    "diting": { "command": "diting", "args": ["mcp"] }
  }
}
```

For [OpenCode](https://opencode.ai) (`opencode.json`): `{"mcp":{"diting":{"type":"local","command":["diting","mcp"],"enabled":true}}}`.

**16 built-in tools (`diting mcp`):** `diting_fetch`, `diting_download`, `diting_search`, `diting_map`, `diting_session_create`, `diting_session_navigate`, `diting_session_snapshot`, `diting_session_click`, `diting_session_input`, `diting_session_eval`, `diting_session_verdict`, `diting_session_close`, `diting_webmcp_list`, `diting_webmcp_call`, `diting_flow_run`, `diting_health`.

</details>

### 2. Local Firecrawl v1/v2 (Dify, Open WebUI, LlamaIndex, LangChain, CrewAI)

Point any Firecrawl SDK or workflow node at `http://127.0.0.1:8089` — `/v1/scrape`, `/v1/search`, `/v1/map` (and `/v2/*`) run locally with $0 API key:

```bash
DITING_BIND=127.0.0.1:8089 diting serve &
export FIRECRAWL_API_URL=http://127.0.0.1:8089 FIRECRAWL_API_KEY=local
curl -sS -X POST http://127.0.0.1:8089/v1/scrape -H 'Content-Type: application/json' \
  -d '{"url":"https://example.com","formats":["markdown"]}'
```

### 3. Playwright (CDP) & WebdriverIO / Selenium (W3C BiDi & Classic)

```js
import { chromium } from "playwright";

const browser = await chromium.connectOverCDP("http://127.0.0.1:8089");
const page = await (browser.contexts()[0] ?? await browser.newContext()).newPage();
await page.goto("https://example.com");
await page.screenshot({ path: "page.png" });
await browser.close();
```

For **W3C WebDriver BiDi** (`97.6%` WPT), connect standalone to `ws://127.0.0.1:8089/session` or upgrade a Classic session via `POST /session` with `{"capabilities":{"alwaysMatch":{"webSocketUrl":true}}}`.

### 4. Generative UI & Build from Source

```bash
diting ui-check examples/agent-ui/2048.html --width 420 --height 720 --tap 210,360 --out preview.png
diting preview examples/agent-ui/snake.html          # live interactive preview in any browser
diting --ui-compositor /tmp/diting-ui.sock           # UDS + POSIX SHM / DMA-BUF compositor

# Build from source (add `,gpu` for Metal/Vulkan/GLES/DX12 hardware 2D)
cargo build --release -p diting-browser --features stealth,screenshot
```

---

## Documentation

- **Standards & Data:** [CONFORMANCE.md](CONFORMANCE.md) · [BENCHMARKS.md](BENCHMARKS.md) · [47-Suite WPT Scorecard](tools/diting-wpt-runner/SCORECARD.md) · [CHANGELOG.md](CHANGELOG.md)
- **Architecture & Guides:** [ARCHITECTURE.md](ARCHITECTURE.md) · [WHY-NO-CHROMIUM.md](WHY-NO-CHROMIUM.md) · [Agent Guide & API Routes (SKILL.md)](SKILL.md) · [INSTALL.md](INSTALL.md) · [LLM Agent Install](llms-install.md) · [PLUGIN_PROTOCOL.md](PLUGIN_PROTOCOL.md)
- **Reproducible Demos:** [10-Task Agent E2E Benchmark](bench/agent-e2e/README.md) · [Native WebMCP Demo](examples/webmcp-demo/README.md) · [Search Plugin Example](examples/plugins/corp-kb/README.md)

## License & Attribution

Diting's JavaScript runtime layer builds on work from Obscura (Apache-2.0); compatibility fixes tracking Obscura are credited as `upstream <commit>`. See [`NOTICE`](NOTICE).

Licensed under **Apache-2.0** — see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE).
