![Diting —— 零 Chromium、单二进制的 Rust + V8 浏览器引擎。](web/brand/social-preview-diting.png)

# Diting

[English](README.md) | 中文

**单个二进制的独立 Rust + V8 浏览器引擎 —— 零 Chromium、零 Docker。**

[![Release](https://img.shields.io/github/v/release/yinnho/diting)](https://github.com/yinnho/diting/releases/latest)
[![CI](https://github.com/yinnho/diting/actions/workflows/ci.yml/badge.svg)](https://github.com/yinnho/diting/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust 1.101 · Edition 2024](https://img.shields.io/badge/Rust-1.101_%C2%B7_Edition_2024-dea584?logo=rust&logoColor=white)](rust-toolchain.toml)
[![V8 15.8 · Chrome 158](https://img.shields.io/badge/V8-15.8_%C2%B7_Chrome_158-4285f4?logo=v8&logoColor=white)](crates/diting_runtime/Cargo.toml)

> 人有 Chrome，Agent 有 Diting。

---

## 一眼对比：为什么选择 Diting

| 维度 | **Diting** | Headless Chrome | Lightpanda |
| --- | --- | --- | --- |
| **部署形态** | **1 个 Rust 单文件**（`~138 MiB`，免浏览器、免 Docker） | `400+ MB` 浏览器全家桶 / Docker | 1 个 Zig 二进制 |
| **内存（冷启 / 10 路 V8）** | **7.1 MB** / **56.2 MB**（`+3.74 MB`/标签，**省 96%**） | `~820 MB` / `~1.8+ GB` | 不支持多 Context |
| **W3C WebDriver BiDi**（`wdspec`） | **97.6%**（`5,539 / 5,674`）—— **全球第 1** | `96.0%`（Chrome 159）· `95.6%`（Firefox 162） | — |
| **WebMainBench**（545 页提取） | **81.82** 自测（`v0.22.0`，p50 `108 ms`）· **67.53** 第三方（**#1**） | `49.86`（p50 `1,463 ms`） | `47.27`（p50 `378 ms`） |
| **官方上游 WPT Tier-A**（47 套件） | **94.59%**（`9,676 / 10,229`，子断言 `99.58%`，`9m16s`） | 参考引擎 | — |
| **Speedometer 3.1**（Apple Silicon） | **40.15** PGO 10 轮均值（稳态 **41.20** · 峰值 **41.81** · **`13/20` 套件反超 Chrome 159** · RSS `606 MB`；非 PGO **35.61**） | `39.10`（RSS `1,548 MB`） | — |
| **CSS / 布局 / 渲染 / GPU / 3D** | 完整 CSS + Flexbox/Grid + 截图/PDF + **Metal/Vulkan/GLES/DX12 2D 与 WebGL2 3D**（1080p 毛玻璃 `10.1 ms`；Three.js 3D `60.2 FPS`；48 kHz Web Audio；Pixel 5 原生 Vulkan） | 完整 Blink + Skia | 无 CSS / 布局 / 渲染 |
| **全协议单端口（`:8089`）** | **REST · 16 工具 MCP · Playwright CDP · BiDi · Firecrawl v1/v2 · WebMCP（`98.8%`）** | 仅 CDP + BiDi | 仅 CDP |

*所有数据严格区分发布版（`v0.23.0` / `v0.22.0` / [WebStone](https://webstone.lexmount.io/?track=webfetch) 独立验证 `v0.18.2`）—— 完整复现脚本与拆解见 [BENCHMARKS.md](BENCHMARKS.md) 与 [CONFORMANCE.md](CONFORMANCE.md)。*

<p align="center">
  <img src="web/charts/fig15-speedometer-v0230-en.png" width="840" alt="Diting v0.23.0 Speedometer 3.1 对比 Chrome 159：PGO 40.15（稳态 41.20，标准版 35.61）在 13/20 个子套件上反超 Chrome 159（39.10），内存 606.3 MB 较 Chrome 省 60.8%，官方 WPT Tier-A 94.59% 零回归，W3C BiDi 97.6% 全球第一。">
</p>

<p align="center">
  <em>观看 45 秒英文旁白发布视频：<a href="https://github.com/yinnho/diting/releases/download/v0.23.0/diting-v0230-launch-en.mp4">Diting v0.23.0 — The 40.15 Leap (1080p MP4)</a> · <a href="https://github.com/yinnho/diting/releases/tag/v0.23.0">v0.23.0 发布说明与五平台二进制下载</a></em>
</p>

---

## 30 秒上手

```bash
brew install yinnho/tap/diting
# 或五平台通用安装脚本（亦支持 `npx -y @yinnho/diting ...` 零安装直跑）：
curl -fsSL https://diting.aginx.net/install.sh -o install.sh && sh install.sh

# 1. 免起服务单次命令行直出（完整 V8 15.8 + Chrome TLS 指纹 + 可选 Metal/Vulkan GPU）
diting markdown example.com                                         # 直出干净 Agent Markdown（较 CDP 省 92% Token）
diting extract example.com --spec '{"title":"h1","about":"p"}'      # CSS 选择器结构化 JSON 抽取
diting screenshot example.com -o page.png --full-page               # PNG 网页截图（另有 `pdf`）
diting search "rust 浏览器引擎" --limit 5                             # 21 引擎元搜索终端直出

# 2. 一条命令接入 MCP（零 Node.js，内置 16 个工具）
diting setup claude-code     # 另支持 cursor / opencode / codex / windsurf / vscode / claude-desktop

# 3. 单端口 :8089 全协议守护进程（REST、CDP、WebDriver BiDi & Classic、Firecrawl v1/v2、WebMCP）
DITING_BIND=127.0.0.1:8089 diting serve
```

**一键接入 MCP：** [Cursor](https://cursor.com/en/install-mcp?name=diting&config=eyJjb21tYW5kIjoibnB4IiwiYXJncyI6WyIteSIsIkB5aW5uaG8vZGl0aW5nIiwibWNwIl19) · [VS Code](https://insiders.vscode.dev/redirect/mcp/install?name=diting&config=%7B%22name%22%3A%22diting%22%2C%22type%22%3A%22stdio%22%2C%22command%22%3A%22npx%22%2C%22args%22%3A%5B%22-y%22%2C%22%40yinnho%2Fditing%22%2C%22mcp%22%5D%7D) · Claude Code：`/plugin install diting --marketplace yinnho/diting`
**在线直达：** [官网](https://diting.aginx.net/) · [47 套件实时 WPT 看板](https://diting.aginx.net/wpt.html) · [标准兼容总表](CONFORMANCE.md) · [性能基准](BENCHMARKS.md) · [版本变更记录](CHANGELOG.md)

---

## 核心架构亮点

- **完整 Rust Web 引擎，彻底告别 Chromium** —— 自研 HTTP/2 + BoringSSL TLS 指纹、HTML5 解析、CSSOM + Cascade、Flexbox/Grid 布局、CPU + `wgpu` 硬件 GPU 2D 光栅化，以及带指针压缩与 `mimalloc` 的内置 V8 15.8（[WHY-NO-CHROMIUM.md](WHY-NO-CHROMIUM.md)）。
- **一个端口 `:8089` 通吃全协议** —— REST、内置 16 工具 MCP stdio、本地零费用平替 Firecrawl v1/v2、Playwright CDP（`connectOverCDP`）、W3C WebDriver Classic & BiDi（`97.6%` WPT）与原生 W3C WebMCP（`ToolManager`、`ToolSource.ready`、`ToolExecutionError`）。
- **省 Token 提取与 0 Token Flow** —— 静态→V8 分层渲染、编号引用 Markdown（`format: "citations"`）、标题级 RAG `chunks`、HTML 表格 JSON、SQLite FTS5 本地缓存，以及将多步操作固化为确定性 JSON Flow（`/flow/run`），10 题 Agent E2E 实测 **省 92.0% Token**。
- **硬件 GPU 2D/3D、48 kHz Web Audio 与沙箱化 Generative UI** —— 零 Chromium 原生运行不可信的 Agent 生成 HTML/CSS/JS 微应用、Canvas 2D 与 WebGL2 3D 游戏（`diting ui-check`、`diting preview`、`diting --ui-compositor`），内置 50 ms JS 死循环强杀、48 MB 堆上限、0% 空载 CPU、多点触控（`touch.id` 0..9）、48 kHz Web Audio DSP，支持 Metal/Vulkan/GLES/DX12（含纯 Bionic 4 库 ARM64 Vulkan 嵌入式直出）。
- **进程外插件扩展** —— 通过本地回环 HTTP 挂载自定义路由或私域搜索源（[`PLUGIN_PROTOCOL.md`](PLUGIN_PROTOCOL.md)）。

<p align="center">
  <img src="web/charts/fig4-wpt-tier-a-evolution.png" width="840" alt="Diting v0.22.0 在 47 套件官方上游 WPT Tier-A 核心集（10,229 用例 @ 632168c802）上的实测演进：从 43.97% 跃升至 94.54%（9,671/10,229），子断言 99.58%，9m30s 跑完，10 套件双 100%、36 套件 >= 90%、43 套件 >= 80%。">
</p>

*`v0.23.0` 实测达 `94.59%`（`9,676 / 10,229` 用例、子断言 `99.58%`、`9m16s`，较 `v0.22.0` 净增 `+5`，报告 SHA-256 `c8319c0d…eb29bb9`）。可审计 `wpt.fyi` 格式 `v0.22.0` 归档报告下载：[`wptreport-v0.22.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.22.0-tier-a-47-suites.json.gz)。*

---

## 开箱即用生态接入

### 1. MCP 客户端（Claude Code / Cursor / OpenCode / Codex / Windsurf / VS Code / Claude Desktop）

```bash
diting setup claude-code    # 写入 ~/.claude.json（加 --local 写 ./.mcp.json）
diting setup cursor         # 写入 ~/.cursor/mcp.json
diting setup --list         # 查看本机客户端配置探测状态
```

<details>
<summary>手动 MCP 配置与内置 16 工具清单</summary>

```json
{
  "mcpServers": {
    "diting": { "command": "diting", "args": ["mcp"] }
  }
}
```

[OpenCode](https://opencode.ai)（`opencode.json`）：`{"mcp":{"diting":{"type":"local","command":["diting","mcp"],"enabled":true}}}`。

**内置 16 个工具（`diting mcp`）：** `diting_fetch`、`diting_download`、`diting_search`、`diting_map`、`diting_session_create`、`diting_session_navigate`、`diting_session_snapshot`、`diting_session_click`、`diting_session_input`、`diting_session_eval`、`diting_session_verdict`、`diting_session_close`、`diting_webmcp_list`、`diting_webmcp_call`、`diting_flow_run`、`diting_health`。

</details>

### 2. 零费用本地平替 Firecrawl v1/v2（Dify / Open WebUI / LlamaIndex / LangChain / CrewAI）

将现有 Firecrawl SDK 或工作流节点的 Base URL 指向 `http://127.0.0.1:8089`，`/v1/scrape`、`/v1/search`、`/v1/map`（及 `/v2/*`）立即免 API Key 本地直跑：

```bash
DITING_BIND=127.0.0.1:8089 diting serve &
export FIRECRAWL_API_URL=http://127.0.0.1:8089 FIRECRAWL_API_KEY=local
curl -sS -X POST http://127.0.0.1:8089/v1/scrape -H 'Content-Type: application/json' \
  -d '{"url":"https://example.com","formats":["markdown"]}'
```

### 3. Playwright（CDP）与 WebdriverIO / Selenium（W3C BiDi & Classic）

```js
import { chromium } from "playwright";

const browser = await chromium.connectOverCDP("http://127.0.0.1:8089");
const page = await (browser.contexts()[0] ?? await browser.newContext()).newPage();
await page.goto("https://example.com");
await page.screenshot({ path: "page.png" });
await browser.close();
```

**W3C WebDriver BiDi**（`97.6%` WPT）：直连 `ws://127.0.0.1:8089/session`，或通过 Classic `POST /session`（`{"capabilities":{"alwaysMatch":{"webSocketUrl":true}}}`）无缝升级握手。

### 4. Generative UI 与源码编译

```bash
diting ui-check examples/agent-ui/2048.html --width 420 --height 720 --tap 210,360 --out preview.png
diting preview examples/agent-ui/snake.html          # 任意浏览器秒开实时交互预览
diting --ui-compositor /tmp/diting-ui.sock           # UDS + POSIX 共享内存 / DMA-BUF 合成器

# 源码构建（追加 `,gpu` 开启 Metal/Vulkan/GLES/DX12 硬件 2D 加速）
cargo build --release -p diting-browser --features stealth,screenshot
```

---

## 文档索引

- **标准与基准：** [CONFORMANCE.md](CONFORMANCE.md) · [BENCHMARKS.md](BENCHMARKS.md) · [47 套件 WPT 成绩单](tools/diting-wpt-runner/SCORECARD.md) · [CHANGELOG.md](CHANGELOG.md)
- **架构与指南：** [ARCHITECTURE.md](ARCHITECTURE.md) · [WHY-NO-CHROMIUM.md](WHY-NO-CHROMIUM.md) · [Agent 指南与 API 路由（SKILL.md）](SKILL.md) · [INSTALL.md](INSTALL.md) · [LLM Agent 安装指引](llms-install.md) · [插件协议 v1](PLUGIN_PROTOCOL.md)
- **可复现示例：** [Agent 10 题 E2E 基准](bench/agent-e2e/README.md) · [原生 WebMCP 实战 Demo](examples/webmcp-demo/README.md) · [私域搜索插件示例](examples/plugins/corp-kb/README.md)

## 许可与致谢

Diting 的 JavaScript 运行时层部分基于 Obscura（Apache-2.0）演进，跟踪上游的兼容修复均以 `upstream <commit>` 标注。详见 [`NOTICE`](NOTICE)。

基于 **Apache-2.0** 协议开源 —— 详见 [`LICENSE`](LICENSE) 及 [`NOTICE`](NOTICE)。
