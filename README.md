![Diting, the information engine built for agents. One Rust binary, own V8, no Chromium.](web/brand/social-preview-diting.png)

# Diting

English | [中文](README.zh-CN.md)

**The browser engine built for AI agents.** One Rust binary, embedded V8 15.8 (Chrome 158), zero Chromium, zero Docker.

[![Release](https://img.shields.io/github/v/release/yinnho/diting)](https://github.com/yinnho/diting/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust 1.101.0 · Edition 2024](https://img.shields.io/badge/Rust-1.101.0_%C2%B7_Edition_2024-dea584?logo=rust&logoColor=white)](rust-toolchain.toml)
[![V8 15.8 · Chrome 158](https://img.shields.io/badge/V8-15.8_%C2%B7_Chrome_158-4285f4?logo=v8&logoColor=white)](crates/diting_runtime/Cargo.toml)
[![X](https://img.shields.io/badge/X-%40aginxbrowser-black?logo=x)](https://x.com/aginxbrowser)

[![Indexed on TensorBlock MCP Index](https://mcp-index.tensorblock.co/v1/servers/github-yinnho-diting-f2ffe989/badge.svg)](https://www.tensorblock.co/mcp/servers/github-yinnho-diting-f2ffe989)
[![HOL Guard](https://hol.org/api/registry/badges/plugin?slug=yinnho%2Fditing&metric=release&format=svg)](https://hol.org/registry/plugins/yinnho%2Fditing?utm_source=hol_marketplace&utm_medium=plugins_badge&utm_campaign=plugins&utm_content=yinnho%2Fditing&ref=plugin-author-be99b4fc)
[![Listed on mcpservers.org](https://mcpservers.org/badge.svg)](https://mcpservers.org/servers/yinnho/diting)
[![Glama MCP server](https://glama.ai/mcp/servers/yinnho/diting/badges/score.svg)](https://glama.ai/mcp/servers/yinnho/diting)
[![Listed on Rustyard](https://rustyard.store/badge.svg)](https://rustyard.store/apps/diting/)
[![Listed on Awesome WebMCP Sites](https://img.shields.io/badge/Listed_on-Awesome_WebMCP_Sites-0b6e4f)](https://github.com/LF3551/awesome-webmcp-sites)

## Quick Start

```bash
brew install yinnho/tap/diting
# or 5-platform installer (or zero-install via `npx -y @yinnho/diting ...`):
curl -fsSL https://diting.aginx.net/install.sh -o install.sh && sh install.sh

# 1. Zero-server one-shot CLI (full V8 15.8 + Stealth + optional Metal/Vulkan GPU)
diting markdown example.com                                         # clean Agent Markdown
diting extract example.com --spec '{"title":"h1","about":"p"}'      # structured JSON via CSS spec
diting screenshot example.com -o page.png --full-page               # PNG screenshot (or `pdf`)
diting search "rust browser engine" --limit 5                       # 21-engine meta-search

# 2. One-command MCP setup (zero Node.js, 16 built-in tools)
diting setup claude-code     # also: cursor, opencode, codex, windsurf, vscode, claude-desktop

# 3. Multi-protocol daemon on :8089 (REST, CDP, WebDriver Classic & BiDi, Firecrawl v1/v2, WebMCP)
DITING_BIND=127.0.0.1:8089 diting serve

# 4. Sandboxed Generative UI preview & self-check
diting ui-check examples/agent-ui/2048.html
diting preview examples/agent-ui/snake.html
```

**One-click MCP:** [Cursor](https://cursor.com/en/install-mcp?name=diting&config=eyJjb21tYW5kIjoibnB4IiwiYXJncyI6WyIteSIsIkB5aW5uaG8vZGl0aW5nIiwibWNwIl19) · [VS Code](https://insiders.vscode.dev/redirect/mcp/install?name=diting&config=%7B%22name%22%3A%22diting%22%2C%22type%22%3A%22stdio%22%2C%22command%22%3A%22npx%22%2C%22args%22%3A%5B%22-y%22%2C%22%40yinnho%2Fditing%22%2C%22mcp%22%5D%7D) · Claude Code: `/plugin install diting --marketplace yinnho/diting`
**Live links:** [Homepage](https://diting.aginx.net/) · [Live WPT Scorecard](https://diting.aginx.net/wpt.html) · [Conformance](CONFORMANCE.md) · [Benchmarks](BENCHMARKS.md) · [Changelog](CHANGELOG.md)

---

## `v0.22.0` at a Glance

| Dimension | Diting `v0.22.0` | Reference / Comparison | Details |
| --- | --- | --- | --- |
| **W3C WebDriver BiDi** (`webdriver/tests/bidi`) | **97.6%** (`5,539 / 5,674`, `74/74` shards, `0` errors) | **#1 globally** ahead of Chrome 159 (`96.0%`) & Firefox 162 (`95.6%`) | [CONFORMANCE.md](CONFORMANCE.md) |
| **WebMainBench** (545 pages) | **81.82** self-run (`545/545`, `108 ms` p50) · **67.53** independent (`v0.18.2`, `103 ms` p50) | **#1** vs. Moli (`55.53`), Chromium 156 (`49.86`), Lightpanda (`47.27`) | [WebStone](https://webstone.lexmount.io/?track=webfetch) · [BENCHMARKS.md](BENCHMARKS.md) |
| **Upstream WPT Tier-A** (47 core suites) | **94.54%** (`9,671 / 10,229`, `99.58%` subtests, `9m 30s`) | **10 suites at 100%** (incl. `WebCryptoAPI 338/338` on BoringSSL), `WebMCP 82/83` (`98.8%`) | [Live Scorecard](https://diting.aginx.net/wpt.html) · [SCORECARD.md](tools/diting-wpt-runner/SCORECARD.md) |
| **Memory & Multi-Tab Density** | **7.1 MB** cold · **56.2 MB** for 10 V8 tabs (`+3.74 MB`/tab) | **-96%** vs. Headless Chrome (`~1.8+ GB` for 10 tabs) | [BENCHMARKS.md](BENCHMARKS.md) |
| **Speedometer 3.1** (3 iters) | **3.05** · **723.7 MB** Peak RSS | **`< 50%`** of headless Chrome's `1,548 MB` RSS (`+108.9%` vs. `v0.20.0`) | [BENCHMARKS.md](BENCHMARKS.md) |
| **Agent Token Efficiency** (10 multi-step tasks) | **1,517 tokens** (`10/10` pass, `88.9 ms` p50) | **-92.0% tokens** vs. CDP screenshot+DOM loop (`18,907` tokens) | [bench/agent-e2e](bench/agent-e2e/README.md) |
| **Playwright / CDP Parity** | **99.90%** Lexbench `0.4.2` (`1,926/1,928`, `k=1` self-run) · L2 `181/181` · Playwright `133/133` | Single **`126.3 MiB`** binary · **`413`** `Cargo.lock` crates (`0` runtime duplicates) | [CONFORMANCE.md](CONFORMANCE.md) |
| **Hardware GPU 2D** (`--features gpu`) | **10.08 ms** 1080p glassmorphism (**100–111 FPS**) | **14.56×** faster than CPU (`4.91×` on Canvas 2D), Metal/Vulkan/GLES/DX12 | [BENCHMARKS.md](BENCHMARKS.md) |

<p align="center">
  <img src="web/charts/fig14-wpt-v0220-gains-en.png" width="840" alt="Diting v0.22.0 Four-Front Gains: W3C WebDriver BiDi 97.6% (#1 globally ahead of Chrome 159 96.0% and Firefox 162 95.6%), WebMainBench 81.82 self-run, Speedometer 3.1 3.05 at 723.7 MB Peak RSS, and BoringSSL crypto consolidation trimming Cargo.lock to 413 crates (WebCryptoAPI 338/338 100%).">
</p>

<p align="center">
  <img src="web/charts/fig4-wpt-tier-a-evolution-en.png" width="840" alt="Diting v0.22.0 progress on 47 curated Tier-A official upstream WPT suites (10,229 cases @ 632168c802): 43.97% to 94.54% (9,671/10,229) and 99.58% subtests in 9m30s; 10 suites at 100%, 36 >= 90%, 43 >= 80%.">
</p>

*Downloadable `wpt.fyi`-compatible `v0.22.0` report: [`wptreport-v0.22.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.22.0-tier-a-47-suites.json.gz).*

---

## Why Diting

- **Full web engine, zero Chromium** — Rust HTTP/CSS/layout/paint + V8 15.8 + BoringSSL in one binary. No browser downloads, no Docker bloat, flat memory curve ([WHY-NO-CHROMIUM.md](WHY-NO-CHROMIUM.md)).
- **Every agent protocol on one port (`:8089`)** — REST, built-in 16-tool MCP stdio, Firecrawl v1/v2, Playwright CDP, W3C WebDriver Classic & BiDi, and native W3C WebMCP (`ToolManager`, `ToolSource.ready`, `ToolExecutionError`).
- **Token-lean extraction & local memory** — tiered static→V8 rendering, clean Markdown with numbered citations (`format: "citations"`), RAG `chunks`, HTML `tables` JSON, 21-engine meta-search, real TLS fingerprints, and SQLite FTS5 cache.
- **Stateful sessions & 0-token Flows** — cookies/storage survive restarts; multi-step agent interactions compile into deterministic JSON Flows (`/flow/run`) that replay with zero LLM tokens.
- **Sandboxed Generative UI** — natively run untrusted Agent-generated HTML/CSS/JS apps and Canvas games (`diting ui-check`, `diting preview`, `diting --ui-compositor`) with a 50 ms JS spin watchdog, 48 MB heap cap, 0% idle CPU, and optional Metal/Vulkan GPU (`--features gpu`).
- **Out-of-process plugins** — extend locally with custom routes or private `search_providers` over loopback HTTP ([`PLUGIN_PROTOCOL.md`](PLUGIN_PROTOCOL.md)).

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
diting --ui-compositor /tmp/diting-ui.sock           # zero-copy UDS + XRGB8888 POSIX SHM compositor

# Build from source (add `,gpu` for Metal/Vulkan/GLES/DX12 hardware 2D)
cargo build --release -p diting-browser --features stealth,screenshot
```

---

## Documentation

- **Standards & Data:** [CONFORMANCE.md](CONFORMANCE.md) · [BENCHMARKS.md](BENCHMARKS.md) · [47-Suite WPT Scorecard](tools/diting-wpt-runner/SCORECARD.md) · [CHANGELOG.md](CHANGELOG.md)
- **Architecture & Guides:** [ARCHITECTURE.md](ARCHITECTURE.md) · [WHY-NO-CHROMIUM.md](WHY-NO-CHROMIUM.md) · [Agent Guide & API Routes (SKILL.md)](SKILL.md) · [INSTALL.md](INSTALL.md) · [LLM Agent Install](llms-install.md) · [PLUGIN_PROTOCOL.md](PLUGIN_PROTOCOL.md)
- **Reproducible Demos:** [10-Task Agent E2E Benchmark](bench/agent-e2e/README.md) · [Native WebMCP Demo](examples/webmcp-demo/README.md) · [Search Plugin Example](examples/plugins/corp-kb/README.md)

## Star History

[![Star History Chart](https://api.star-history.com/svg?repos=yinnho/diting&type=Date)](https://star-history.com/#yinnho/diting&Date)

## Acknowledgements & License

Diting's JavaScript runtime layer builds on work from [Obscura](https://github.com/h4ckf0r0day/obscura) (Apache-2.0); compatibility fixes tracking Obscura are credited as `upstream <commit>`. See [`NOTICE`](NOTICE).

Licensed under **Apache-2.0** — see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE).
