<p align="center"><img src="web/brand/icon.svg" width="160" alt="Diting"></p>

# Diting

[English](README.md) | 中文

**为 agent 而生的信息引擎。** 一个 Rust 二进制，零 Chromium、零 Docker。看、读、搜、操作、记忆。

[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Release](https://img.shields.io/github/v/release/yinnho/diting)](https://github.com/yinnho/diting/releases/latest)
[![skills.sh](https://skills.sh/b/yinnho/diting)](https://skills.sh/yinnho/diting)
[![X](https://img.shields.io/badge/X-%40diting-black?logo=x)](https://x.com/diting)

> 人有 Chrome，Agent 有 Diting。

```bash
curl -fsSL https://raw.githubusercontent.com/yinnho/diting/main/install.sh | sh
diting  # → HTTP 服务在 :8089，以下全部是普通 REST
```

<video src="https://github.com/yinnho/diting/releases/download/v0.7.0/diting-vs-competitors-2026-09.mp4" controls muted width="720"></video>

*历史片段，素材来自 [v0.7.0](https://github.com/yinnho/diting/releases/tag/v0.7.0) 发布资产。2026-09 历史自测对比（好网络）：出文本快 7.6 倍（弱网 5.4 倍）、内存省约 10 倍。*

## 为什么 agent 需要自己的信息引擎

现有的"浏览器自动化"是给人调试或一次性抓取用的。agent 需要的是五件事一体——**看、读、搜、操作、记忆**——而且要便宜：

- 出可用文本比 headless Chrome **快 5.4× ～ 7.6×**（同 20 页同网络自测：好网络 p50 532 ms vs 4,053 ms；弱网络 p50 2,192 ms vs 11,854 ms）
- **冷启动 ~25 MB、日常静态使用全程 <40 MB**（整进程实测）；重 JS 页也只要 ~150 MB，而 Chrome 是**每页** ~2 GB
- Chrome 的 dump-DOM 有 5/40 次连 DOM 都出不来，我们 **0 次硬失败**

Agent 的总成本 = 信息引擎效率 × 模型效率。这里是引擎那一半。

## 生态兼容性实测（Lexbench 0.4.2）

在完整 1,928 题 [Lexbench-Headless-Browser](https://github.com/lexmount/Lexbench-Headless-Browser)（`0.4.2`）评测集上覆盖原生 CDP、W3C WebDriver Classic、全部 14 个 L1 驱动与工具套件（Playwright、Puppeteer、Selenium、chromedp、rod、chromiumoxide、Ferrum、pydoll、cdp-use、Stagehand、Chrome DevTools MCP、chrome-remote-interface、agent-browser、agent-browser scenarios）及 3 个 L2 Web 平台套件（188 题语义测试）：

| 引擎 | 版本 | 通过 / 总题数 | 通过率 |
| --- | --- | ---: | ---: |
| **Diting** | **0.12.1 (`dab532f4`)** | **1,926 / 1,928** | **99.90%** |
| [Moli](https://github.com/lexmount/moli) | 1.1.17 | 1,795 / 1,928 | 93.10% |
| [Lightpanda](https://github.com/lightpanda-io/browser) | 1.0.1 | 1,569 / 1,928 | 81.38% |
| [Obscura](https://github.com/h4ckf0r0day/obscura) | 0.2.4 | 1,161 / 1,928 | 60.22% |

- **17 / 18 个子集满分 100.00%**：全部 14 个外部 L1 驱动与工具套件（`l1.playwright` 142/142、`l1.puppeteer` 143/143、`l1.selenium` 87/87、`l1.agent_browser_tool` 78/78、`l1.chrome_devtools_mcp` 90/90、`chromedp`/`rod`/`chromiumoxide`/`ferrum`/`pydoll`/`cdp_use`/`stagehand`/`chrome_remote_interface` 全部 92/92、`l1.agent_browser_scenarios`）及全部 3 个 L2 Web 平台套件 `l2.web_platform`、`l2.playwright`、`l2.puppeteer`（`188 / 188`）。
- **`l1.raw_cdp`：373 / 375（99.47%）**，接入原生 V8 Inspector（`Debugger.*` 26/26、`Profiler.*` 11/11、`Tracing.*` 3/3）及原生 Service Worker 运行时（`FetchEvent` 拦截与 `Network.setBypassServiceWorker`）。
- **全量仅剩 2 题**：均硬编码要求 `Browser.getVersion().product` 包含 `"Chrome"`（Diting 坚持诚实自报 `diting/<version>`）。
- *评测口径*：竞品数据引自 Lexbench 官方 `0.4.2` 报告（`four_engine_full_20261016b`，`k=3`）；Diting 数据为同一数据集单次全量实测（`diting_dab532f4_full1928`，`seed=official20260709`，`--score-mode independent`，`k=1`，耗时 3 分 17 秒，`v0.13.x` 复核一致，二进制由 `cargo build --release -p diting-browser --features screenshot` 构建）。

## Web 平台兼容、WebMCP 与正文提取（`v0.13.2`）

- **`moli-wpt-compat` 兼容夹具集（1,311 项：`upstream` 866 + `ported` 445）**：默认 15s 档通过 **1,278 / 1,311（97.48%）**，60s 档通过 **1,280 / 1,311（97.64%）**（`695f6df8`），**34 个核心子套件 100% 满分**（`upstream/html` 139/139、`upstream/WebCryptoAPI` 205/205 含纯 Rust Ed448/X448 与 AES-192、`upstream/dom` 66/66、`upstream/fetch` 31/31、`upstream/FileAPI` 27/27、`ported/navigation` 29/29、`upstream/webstorage` 18/18、`ported/indexeddb` 17/17、`upstream/url` 17/17、`upstream/xhr` 15/15、`ported/websockets` 12/12、`ported/sharedworker` 12/12、`upstream/css` 4/4）。独立运行器已随仓开源（`tools/diting-wpt-runner/`）。
- **原生 WebMCP（默认开启）**：完整实现命令式 API（`document.modelContext`）、声明式表单工具（`SubmitEvent.agentInvoked` / `respondWith()`、`:tool-form-active` / `:tool-submit-active`）及 CDP `WebMCP` 协议域（`enable` / `disable` / `invokeTool` / `cancelInvocation` 及生命周期事件）——默认 15s 档 **69 / 71（97.18%）**，60s 档 **71 / 71（100%）**。
- **CDP 深度语义冒烟（`final12_cdp_smoke_65`）**：可运行引擎能力组 **61 / 61（100.0%）** 全过（总 65 组中剔除 3 组安全/策略差异与 1 组忽略 `--endpoint` 的测试脚本），0 panic；6 大核心组 **269 / 269（100%）**。
- **WebMainBench（545 样本，`use_llm=False`）**：官方上游已合入 `opendatalab/WebMainBench#78`（`corrected-545`：综合 43.17%、`code_edit` 90.43%，n=110）；本地最新复测严格全量综合 **44.62%** / 有效 GT 综合 **68.40%**（`code_edit` **93.43%**，n=107），单页 **p50 12.3 ms**。
- **空载功耗**：0–1 个空闲会话 **CPU 0.00%**，5 个空闲会话 **0.25%**（消除空闲标签页周期性 V8 GC 轮询）。

## 它能做什么

- **完整 Web 栈，不依赖 Chromium**——V8 + 自有 Rust HTTP/CSS/布局/绘制栈装进一个二进制。截图与渲染内置，无需下载任何东西、无需沙箱
- **真实 TLS 指纹**——生产级伪装，通过边缘检查；无指纹引擎吃 403 的地方我们过得去。CAPTCHA 与挑战页被检测、等待并如实上报，不会把挑战页当内容交出去
- **有状态会话**——登录态可注入、可导出、跨重启存活。同一个会话 id 回来时还是登录的
- **分层渲染**——静态页 ~100 ms 直出；只有页面真需要 JS 时才起 V8。每个响应都标明是哪一层服务的
- **聚合搜索**——7 类 21 个原生引擎（含中文互联网），并发查询、合并去重；命中带章节级摘要
- **Flow**——agent 摸出来的多步操作沉淀为可重放的 JSON 文档：重跑零模型 token
- **文档与视频产出**——markdown → 确定性 HTML + 图表（同输入同字节）；页面集导出 PDF / PPTX / DOCX 与确定性时间轴 MP4 视频
- **进程外插件扩展**——可选本地插件（`~/.diting/plugins/<id>/plugin.json`，详见 [`PLUGIN_PROTOCOL.md`](PLUGIN_PROTOCOL.md)）通过本地回环 HTTP 挂载自定义路由或增量私域搜索源 `search_providers`（`GET /plugins` 可观测，`DITING_NO_PLUGINS=1` 一键关闭），核心单二进制保持 100% 自包含
- **回执文化**——每次 fetch 报告服务层级、重定向链、内容哈希。agent 依据"实际发生了什么"行动
- **本地记忆**——fetch/搜索缓存（SQLite FTS5），中文子串匹配，读过的不重付网络费

## 快速开始

```bash
# 一行安装器：macOS（Apple Silicon / Intel）、Linux（x86_64 / arm64）、Windows（git-bash）
curl -fsSL https://raw.githubusercontent.com/yinnho/diting/main/install.sh -o install.sh
less install.sh && sh install.sh

# 或源码构建（全特性）
cargo build --release --features stealth,screenshot

diting &  # 监听 :8089
curl :8089/health          # → {"status":"ok","engine":"diting"}
curl -X POST :8089/fetch -d '{"url":"https://example.com"}' | jq -r .markdown
curl -X POST :8089/search -d '{"query":"rust 浏览器引擎"}' | jq '.results[:3]'
curl -X POST :8089/session/create -d '{"url":"https://example.com"}'  # → session_id
```

Playwright 走同一端口的 CDP。`/json/version` 报 `diting`；页面里的 UA 仍是 Chrome。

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

这条路径再加上 `locator.click()`、`locator.fill()` 和 `page.setContent()`。屏幕外的目标会滚进视口。可以同时接多个 CDP 客户端。一个连接断开时，只关掉它自己打开的页面。

## 它的位置

Computer-use agent 有两层：GUI 层驱动整个桌面；**引擎层**让页面本身成为机器。Diting 是引擎层——DOM 动作进、结构化状态出，每会话一个进程而不是一台虚拟机。它是实时检索仪器，不是爬虫：没有跟随链接的递归、内置每域名预算、robots.txt 默认不拦（运营者可开）。

Apache-2.0 自托管——单个本地二进制，零外部运行时依赖。

## 文档

- [Agent 指南与路由速查](SKILL.md) · [插件协议 v1](PLUGIN_PROTOCOL.md) · [LLM agent 安装指引](llms-install.md)
- 兼容 Firecrawl 客户端（`/v1/scrape`），任何 HTTP 客户端即接即用——无需 SDK

## Star History

[![Star History Chart](https://api.star-history.com/svg?repos=yinnho/diting&type=Date)](https://star-history.com/#yinnho/diting&Date)

## 致谢

diting 的 JavaScript 运行时层建立在 [Obscura](https://github.com/h4ckf0r0day/obscura)（Apache-2.0）的工作之上。
许多兼容性修复跟随 Obscura 的改动，并在源码注释中以 `upstream <commit>` 标注来源。详见 [`NOTICE`](NOTICE)。

## 许可

Apache-2.0，详见 [`LICENSE`](LICENSE) 与 [`NOTICE`](NOTICE)。
