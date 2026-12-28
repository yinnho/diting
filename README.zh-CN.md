![Diting，为 agent 而生的信息引擎。一个 Rust 二进制，自有 V8，无 Chromium。](web/brand/social-preview-diting.png)

# Diting

[English](README.md) | 中文

**为 AI Agent 而生的信息引擎。** 单个 Rust 二进制，内置 V8 15.8（Chrome 158），零 Chromium、零 Docker。

[![Release](https://img.shields.io/github/v/release/yinnho/diting)](https://github.com/yinnho/diting/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust 1.101.0 · Edition 2024](https://img.shields.io/badge/Rust-1.101.0_%C2%B7_Edition_2024-dea584?logo=rust&logoColor=white)](rust-toolchain.toml)
[![V8 15.8 · Chrome 158](https://img.shields.io/badge/V8-15.8_%C2%B7_Chrome_158-4285f4?logo=v8&logoColor=white)](crates/diting_runtime/Cargo.toml)
[![X](https://img.shields.io/badge/X-%40aginxbrowser-black?logo=x)](https://x.com/aginxbrowser)

[![Indexed on TensorBlock MCP Index](https://mcp-index.tensorblock.co/v1/servers/github-yinnho-diting-f2ffe989/badge.svg)](https://www.tensorblock.co/mcp/servers/github-yinnho-diting-f2ffe989)
[![HOL Guard](https://hol.org/api/registry/badges/plugin?slug=yinnho%2Fditing&metric=release&format=svg)](https://hol.org/registry/plugins/yinnho%2Fditing?utm_source=hol_marketplace&utm_medium=plugins_badge&utm_campaign=plugins&utm_content=yinnho%2Fditing&ref=plugin-author-be99b4fc)
[![Listed on mcpservers.org](https://mcpservers.org/badge.svg)](https://mcpservers.org/zh-CN/servers/yinnho/diting)
[![Glama MCP server](https://glama.ai/mcp/servers/yinnho/diting/badges/score.svg)](https://glama.ai/mcp/servers/yinnho/diting)
[![Listed on Rustyard](https://rustyard.store/badge.svg)](https://rustyard.store/apps/diting/)
[![skills.sh](https://skills.sh/b/yinnho/diting)](https://skills.sh/yinnho/diting)
[![Listed on Awesome WebMCP Sites](https://img.shields.io/badge/Listed_on-Awesome_WebMCP_Sites-0b6e4f)](https://github.com/LF3551/awesome-webmcp-sites)

> 人有 Chrome，Agent 有 Diting。

## 30 秒上手

```bash
brew install yinnho/tap/diting
# 或五平台通用安装脚本（亦支持 `npx -y @yinnho/diting ...` 零安装直跑）：
curl -fsSL https://diting.aginx.net/install.sh -o install.sh && sh install.sh

# 1. 免起服务单次命令行直出（完整 V8 15.8 + Stealth + 可选 Metal/Vulkan GPU）
diting markdown example.com                                         # 直出干净 Agent Markdown
diting extract example.com --spec '{"title":"h1","about":"p"}'      # CSS 选择器结构化 JSON 抽取
diting screenshot example.com -o page.png --full-page               # PNG 网页截图（另有 `pdf`）
diting search "rust 浏览器引擎" --limit 5                             # 21 引擎元搜索终端直出

# 2. 一条命令接入 MCP（零 Node.js，内置 16 个工具）
diting setup claude-code     # 另支持 cursor / opencode / codex / windsurf / vscode / claude-desktop

# 3. 单端口 :8089 全协议守护进程（REST、CDP、WebDriver Classic & BiDi、Firecrawl v1/v2、原生 WebMCP）
DITING_BIND=127.0.0.1:8089 diting serve

# 4. 沙箱化 Generative UI 自检与实时交互预览
diting ui-check examples/agent-ui/2048.html
diting preview examples/agent-ui/snake.html
```

**一键接入 MCP：** [Cursor](https://cursor.com/en/install-mcp?name=diting&config=eyJjb21tYW5kIjoibnB4IiwiYXJncyI6WyIteSIsIkB5aW5uaG8vZGl0aW5nIiwibWNwIl19) · [VS Code](https://insiders.vscode.dev/redirect/mcp/install?name=diting&config=%7B%22name%22%3A%22diting%22%2C%22type%22%3A%22stdio%22%2C%22command%22%3A%22npx%22%2C%22args%22%3A%5B%22-y%22%2C%22%40yinnho%2Fditing%22%2C%22mcp%22%5D%7D) · Claude Code：`/plugin install diting --marketplace yinnho/diting`
**在线直达：** [官网](https://diting.aginx.net/) · [47 套件实时 WPT 看板](https://diting.aginx.net/wpt.html) · [标准兼容总表](CONFORMANCE.md) · [性能基准](BENCHMARKS.md) · [版本变更记录](CHANGELOG.md)

---

## `v0.22.0` 核心实测一览

| 维度 | Diting `v0.22.0` | 参照 / 对比 | 详细数据 |
| --- | --- | --- | --- |
| **W3C WebDriver BiDi**（`webdriver/tests/bidi`） | **97.6%**（`5,539 / 5,674`，`74/74` 分片，`0` 报错） | **全球第 1**，超越 Chrome 159（`96.0%`）与 Firefox 162（`95.6%`） | [CONFORMANCE.md](CONFORMANCE.md) |
| **WebMainBench**（545 页正文提取） | **81.82** 本机自测（`545/545`，p50 `108 ms`）· **67.53** 第三方实测（`v0.18.2`，p50 `103 ms`） | **排名第 1**，领先 Moli（`55.53`）、Chromium 156（`49.86`）、Lightpanda（`47.27`） | [WebStone](https://webstone.lexmount.io/?track=webfetch) · [BENCHMARKS.md](BENCHMARKS.md) |
| **官方上游 WPT Tier-A**（47 核心套件） | **94.54%**（`9,671 / 10,229`，子断言 `99.58%`，`9m 30s`） | **10 套件双 100% 满分**（含 BoringSSL `WebCryptoAPI 338/338`），`WebMCP 82/83`（`98.8%`） | [实时看板](https://diting.aginx.net/wpt.html) · [SCORECARD.md](tools/diting-wpt-runner/SCORECARD.md) |
| **内存与多标签密度** | **7.1 MB** 冷启动 · **56.2 MB** 跑 10 路并发 V8（`+3.74 MB`/标签） | 比 Headless Chrome（10 标签 `~1.8+ GB`）省 **96%** 内存 | [BENCHMARKS.md](BENCHMARKS.md) |
| **Speedometer 3.1**（3 轮） | **3.05** · 峰值 RSS **723.7 MB** | 峰值内存不足同机无头 Chrome（`1,548 MB`）一半（较 `v0.20.0` `+108.9%`） | [BENCHMARKS.md](BENCHMARKS.md) |
| **Agent 上下文省耗**（10 项多步任务） | **1,517 Token**（`10/10` 全通，p50 `88.9 ms`） | 较「CDP 截图 + DOM 循环」（`18,907` Token）**节省 92.0%** | [bench/agent-e2e](bench/agent-e2e/README.md) |
| **Playwright / CDP 生态兼容** | Lexbench `0.4.2` **99.90%**（`1,926/1,928`，`k=1` 自测）· L2 `181/181` · Playwright `133/133` | 单二进制 **`126.3 MiB`** · `Cargo.lock` 仅 **`413`** 包（`0` 运行时重复） | [CONFORMANCE.md](CONFORMANCE.md) |
| **硬件 GPU 2D 加速**（`--features gpu`） | 1080p 毛玻璃 **10.08 ms**（**100–111 FPS**） | 较纯 CPU 快 **14.56×**（Canvas 2D 快 **4.91×**），支持 Metal/Vulkan/GLES/DX12 | [BENCHMARKS.md](BENCHMARKS.md) |

<p align="center">
  <img src="web/charts/fig14-wpt-v0220-gains-zh.png" width="840" alt="Diting v0.22.0 四线跃升实测：W3C WebDriver BiDi 97.6% 登顶全球第一、WebMainBench 81.82 自测、Speedometer 3.1 3.05 且峰值 RSS 压至 723.7 MB、全栈 BoringSSL 瘦身至 413 包（WebCryptoAPI 338/338 满分）。">
</p>

<p align="center">
  <img src="web/charts/fig4-wpt-tier-a-evolution.png" width="840" alt="Diting v0.22.0 在 47 套件官方上游 WPT Tier-A 核心集（10,229 用例 @ 632168c802）上的实测演进：从 43.97% 跃升至 94.54%（9,671/10,229），子断言 99.58%，9m30s 跑完，10 套件双 100%、36 套件 >= 90%、43 套件 >= 80%。">
</p>

*可审计 `wpt.fyi` 格式 `v0.22.0` 报告下载：[`wptreport-v0.22.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.22.0-tier-a-47-suites.json.gz)。*

---

## 为什么选择 Diting

- **完整 Web 引擎，彻底告别 Chromium** —— 自研 Rust HTTP/CSS/布局/绘制 + V8 15.8 + BoringSSL 打进单文件，免浏览器下载、免 Docker 膨胀、内存平直回收（[WHY-NO-CHROMIUM.md](WHY-NO-CHROMIUM.md)）。
- **一个端口 `:8089` 通吃全协议** —— REST、内置 16 工具 MCP stdio、Firecrawl v1/v2、Playwright CDP、W3C WebDriver Classic & BiDi 与原生 W3C WebMCP（`ToolManager`、`ToolSource.ready`、`ToolExecutionError`）。
- **省 Token 提取与本地记忆** —— 静态→V8 分层渲染、编号引用 Markdown（`format: "citations"`）、标题级 RAG `chunks`、HTML 表格 JSON、21 引擎元搜索（含中文互联网）、真实 TLS 指纹与 SQLite FTS5 本地缓存。
- **持久化会话与 0 Token Flow** —— Cookie 与存储跨重启存活；Agent 摸索出的多步操作固化为确定性 JSON Flow（`/flow/run`），重跑零大模型 Token。
- **沙箱化 Generative UI 运行时** —— 零 Chromium 原生运行不可信的 Agent 生成 HTML/CSS/JS 微应用与 Canvas 游戏（`diting ui-check`、`diting preview`、`diting --ui-compositor`），内置 50 ms JS 死循环强杀、48 MB 堆上限、0% 空载 CPU 与可选 Metal/Vulkan GPU 加速。
- **进程外插件扩展** —— 通过本地回环 HTTP 挂载自定义路由或私域搜索源（[`PLUGIN_PROTOCOL.md`](PLUGIN_PROTOCOL.md)）。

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
diting --ui-compositor /tmp/diting-ui.sock           # 零拷贝 UDS + XRGB8888 POSIX 共享内存合成器

# 源码构建（追加 `,gpu` 开启 Metal/Vulkan/GLES/DX12 硬件 2D 加速）
cargo build --release -p diting-browser --features stealth,screenshot
```

---

## 文档索引

- **标准与基准：** [CONFORMANCE.md](CONFORMANCE.md) · [BENCHMARKS.md](BENCHMARKS.md) · [47 套件 WPT 成绩单](tools/diting-wpt-runner/SCORECARD.md) · [CHANGELOG.md](CHANGELOG.md)
- **架构与指南：** [ARCHITECTURE.md](ARCHITECTURE.md) · [WHY-NO-CHROMIUM.md](WHY-NO-CHROMIUM.md) · [Agent 指南与 API 路由（SKILL.md）](SKILL.md) · [INSTALL.md](INSTALL.md) · [LLM Agent 安装指引](llms-install.md) · [插件协议 v1](PLUGIN_PROTOCOL.md)
- **可复现示例：** [Agent 10 题 E2E 基准](bench/agent-e2e/README.md) · [原生 WebMCP 实战 Demo](examples/webmcp-demo/README.md) · [私域搜索插件示例](examples/plugins/corp-kb/README.md)

## Star History

[![Star History Chart](https://api.star-history.com/svg?repos=yinnho/diting&type=Date)](https://star-history.com/#yinnho/diting&Date)

## 致谢与许可

Diting 的 JavaScript 运行时层建立在 [Obscura](https://github.com/h4ckf0r0day/obscura)（Apache-2.0）的工作之上，相关兼容性修复在源码注释中以 `upstream <commit>` 标注。详见 [`NOTICE`](NOTICE)。

基于 **Apache-2.0** 协议开源 —— 详见 [`LICENSE`](LICENSE) 与 [`NOTICE`](NOTICE)。
