![Diting，为 agent 而生的信息引擎。一个 Rust 二进制，自有 V8，无 Chromium。](web/brand/social-preview-diting.png)

<p align="center"><img src="web/brand/icon.svg" width="160" alt="Diting"></p>

# Diting

[English](README.md) | 中文

**为 agent 而生的信息引擎。** 一个 Rust 二进制，零 Chromium、零 Docker。看、读、搜、操作、记忆。

[![Indexed on TensorBlock MCP Index](https://mcp-index.tensorblock.co/v1/servers/github-yinnho-diting-f2ffe989/badge.svg)](https://www.tensorblock.co/mcp/servers/github-yinnho-diting-f2ffe989)
[![HOL Guard](https://hol.org/api/registry/badges/plugin?slug=yinnho%2Fditing&metric=release&format=svg)](https://hol.org/registry/plugins/yinnho%2Fditing?utm_source=hol_marketplace&utm_medium=plugins_badge&utm_campaign=plugins&utm_content=yinnho%2Fditing&ref=plugin-author-be99b4fc)

[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust 1.101.0 · Edition 2024](https://img.shields.io/badge/Rust-1.101.0_%C2%B7_Edition_2024-dea584?logo=rust&logoColor=white)](rust-toolchain.toml)
[![V8 15.8 · Chrome 158](https://img.shields.io/badge/V8-15.8_%C2%B7_Chrome_158-4285f4?logo=v8&logoColor=white)](crates/diting_runtime/Cargo.toml)
[![Release](https://img.shields.io/github/v/release/yinnho/diting)](https://github.com/yinnho/diting/releases/latest)
[![Listed on Awesome WebMCP Sites](https://img.shields.io/badge/Listed_on-Awesome_WebMCP_Sites-0b6e4f)](https://github.com/LF3551/awesome-webmcp-sites)
[![Listed on mcpservers.org](https://mcpservers.org/badge.svg)](https://mcpservers.org/zh-CN/servers/yinnho/diting)
[![Listed on Rustyard](https://rustyard.store/badge.svg)](https://rustyard.store/apps/diting/)
[![skills.sh](https://skills.sh/b/yinnho/diting)](https://skills.sh/yinnho/diting)
[![X](https://img.shields.io/badge/X-%40aginxbrowser-black?logo=x)](https://x.com/aginxbrowser)

> 人有 Chrome，Agent 有 Diting。

```bash
brew install yinnho/tap/diting
# 或五平台通用安装脚本（也支持 `npx -y @yinnho/diting ...` 零安装直跑）：
curl -fsSL https://diting.aginx.net/install.sh -o install.sh && sh install.sh

# 免起服务命令行直出（内置 V8 15.8 + Stealth + 可选 Metal/Vulkan GPU）
diting markdown example.com                                         # → 直出干净 Agent Markdown
diting html example.com                                             # → JS 渲染后的完整 HTML
diting extract example.com --spec '{"title":"h1","about":"p"}'      # → CSS 选择器结构化 JSON 抽取
diting screenshot example.com -o page.png --full-page               # → PNG 网页截图
diting pdf example.com -o page.pdf                                  # → 分页矢量 PDF 导出
diting search "rust browser engine" --limit 5                       # → 21 引擎元搜索终端直出

# 服务模式、MCP 与 Generative UI
diting setup claude-code                     # → 一键接入 MCP（另支持 cursor / opencode / codex / windsurf / vscode）
DITING_BIND=127.0.0.1:8089 diting serve      # → HTTP、CDP、WebDriver Classic 与 BiDi（GET/POST /session）、Firecrawl v1/v2 与原生 WebMCP 共用 :8089
diting mcp                                   # → 内置 MCP JSON-RPC 2.0 stdio 服务（16 工具，零 Node.js）
diting ui-check examples/agent-ui/2048.html  # → 沙箱化 Generative UI 自检门禁（JSON 回执，50ms Watchdog）
diting preview examples/agent-ui/snake.html  # → 任意浏览器秒开 Agent 生成 HTML 交互预览（零 Chromium）
```

**一键安装 MCP：** [Cursor 一键接入](https://cursor.com/en/install-mcp?name=diting&config=eyJjb21tYW5kIjoibnB4IiwiYXJncyI6WyIteSIsIkB5aW5uaG8vZGl0aW5nIiwibWNwIl19) · [VS Code 一键接入](https://insiders.vscode.dev/redirect/mcp/install?name=diting&config=%7B%22name%22%3A%22diting%22%2C%22type%22%3A%22stdio%22%2C%22command%22%3A%22npx%22%2C%22args%22%3A%5B%22-y%22%2C%22%40yinnho%2Fditing%22%2C%22mcp%22%5D%7D) · Claude Code：`/plugin install diting --marketplace yinnho/diting` · [标准兼容性总表 (CONFORMANCE)](CONFORMANCE.md) · [性能与 GPU 基准 (BENCHMARKS)](BENCHMARKS.md)

[![Diting v0.19.0 — 103 毫秒发布片：Rust 1.101.0 (Edition 2024) + Chrome 158 同源 V8 15.8 单文件零 Chromium，冷启动 7.1 MB / 10 并发 V8 仅 56.2 MB、Tailwind 4K 5.25x、47 套件官方 WPT 92.40%、独立第三方 WebStone WebMainBench #1（67.53 分，103 ms 中位耗时较 Chromium 156 快 14.2 倍）](https://diting.aginx.net/videos/v0190-film-b-103ms.gif)](https://diting.aginx.net/videos/diting-v0190-film-b-103-milliseconds-en.mp4)

*v0.19.0 发布片（1080p MP4）：[**103 Milliseconds (28s)**](https://diting.aginx.net/videos/diting-v0190-film-b-103-milliseconds-en.mp4)（[X 首发](https://x.com/aginxbrowser/status/2136498334604902588)）· [Inside One Binary (32s)](https://diting.aginx.net/videos/diting-v0190-film-a-inside-one-binary-en.mp4) · [10 Agents, 56 MB (34s)](https://diting.aginx.net/videos/diting-v0190-film-c-10-agents-56mb-en.mp4) · [v0.18.4 总览片](https://diting.aginx.net/videos/v0184-agent-demo.mp4) · 47 套件交互式 WPT 看板（`v0.22.0` 实测 **94.54%** / `9,671 / 10,229`、**10 套件双 100%**、子断言 **99.58%**、**36 套件 ≥ 90%**、**43 套件 ≥ 80%**、**9m30s** · BiDi **97.6% 全球第 1**）：[diting.aginx.net/wpt.html](https://diting.aginx.net/wpt.html) · [SCORECARD.md](tools/diting-wpt-runner/SCORECARD.md) · [官网](https://diting.aginx.net/)*

## 为什么 agent 需要自己的信息引擎

现有的"浏览器自动化"是给人调试或一次性抓取用的。agent 需要的是五件事一体——**看、读、搜、操作、记忆**——而且要便宜：

<p align="center">
  <img src="web/charts/fig9-v0180-engine-comparison-zh.png" width="760" alt="主流 Agent 浏览器引擎实力对比：Diting v0.18、Crawl4AI、Lightpanda、Chrome/Playwright、Firecrawl 自托管、Browser Use 在低内存占用、页面加载速度、Token 省耗、网页兼容性、多标签并发密度、零依赖部署、内置 Agent 协议 7 项维度的横向对比。同任务实测对比 Chrome：冷启动 11.8 MB vs 820 MB RSS、LLM Token -92.0%、提取可用正文快 7.6 倍、Lexbench 99.9% / WPT 81.2% 且零 Chromium。">
</p>

- **第三方独立评测 [WebStone](https://webstone.lexmount.io/?track=webfetch) 官方双榜第一（维护者基于 `v0.18.2` 实测）+ `v0.22.0` 自测跃升 `81.82`**：**WebMainBench（545 页冻存 HTML）全部 6 款浏览器第 1 名**，综合 **67.53**（领先 Moli 1.1.31 `55.53` 整整 **+12.00 分**、领先 Chromium 156 `49.86` **+17.67 分**、领先 Lightpanda `47.27` **+20.26 分**；p50 仅 **103 ms**，比 Moli 快 **4.4×**、比 Chromium 快 **14.2×**，见 [`webstone-site#56`](https://github.com/lexmount/webstone-site/pull/56#issuecomment-7979093738)）；**LexBench Web Fetch（532 题在线实测）全部 6 个本地配置第 1 名**，Full **69.2%** / Main **83.3%**（[`webstone#515`](https://github.com/lexmount/webstone/pull/515)）。另 `v0.22.0` 本机真实浏览器 + 官方打分器自测达 **`545/545`（100.0% OK）、综合 `81.82`**（较 `v0.21.0` `75.28` 再升 **`+6.54`**、较独立发布 `v0.18.2` `67.53` 升 **`+14.29`**、领先第 2 名 Moli `55.53` **`+26.29`**；`text_edit 73.83`、`code_edit 92.31`、`table_edit 82.43`、`table_TEDS 72.72`、`formula_edit 87.80`，p50 `108.1 ms`）
- **7.1 MB 冷启动，10 路并发 V8 会话仅 56.2 MB**（对比 Headless Chrome `~1.8+ GB` 省 **96%** 内存），全关回落至 `14.9–15.3 MB`——**Speedometer 3.1（`v0.22.0`，3 轮）**总分再跃升至 **`3.05`**（较 `v0.21.0` `2.49` **`+22.5%`**、较 `v0.20.0` `1.46` **`+108.9%`**；`37.55s`，`TodoMVC-jQuery -31.0%`、`Lit-Complex-DOM -17.6%`），**峰值 RSS 进一步压低至 `723.7 MB`**（较 `v0.20.0` `1,868.9 MB` 暴降 **`-61.3%`**，不到同机无头 Chrome `1,548.3 MB` 的一半）
- **比 Headless Chrome 快 5.4× ～ 7.6×** 直出干净 Markdown / 编号引用，多步 Agent 任务**节省 92.0% 模型上下文 Token**（`1,517` vs `18,907`）
- **一行命令接通全协议栈——W3C WebDriver BiDi 跃居全球第一**：`diting setup <客户端>` 自动把**内置 16 工具 MCP**（零 Node.js）写入 Claude Code / Cursor / OpenCode / Codex / Windsurf / VS Code / Claude Desktop；同一进程 `:8089` 同时提供 **Firecrawl v1/v2 兼容层**、**Playwright CDP**（Lexbench 0.4.2 99.90%）、**原生 W3C WebDriver Classic 与 BiDi**（`GET /session` 及 `POST /session` 带 `webSocketUrl: true`，官方上游 WPT `webdriver/tests/bidi` 实测 **`97.6%` / `5,539 / 5,674` 通过，74/74 分片 0 报错 0 超时，`123.08s`**——**超越 Chrome 159 稳定版 `96.0%` 与 Firefox 162 稳定版 `95.6%` 位列全球第 1**；即使按严格 6s 超时上限仍达 `97.5%`）、**21 引擎元搜索**与**原生 W3C WebMCP**（`ToolManager`、`ToolSource.ready`、`[Serializable] ToolExecutionError`）
- **引擎优先的标准兼容、BoringSSL 归一与极简安全底盘**：47 套件官方上游 WPT Tier-A 达 **`94.54%`**（`9,671 / 10,229`、较 `v0.21.0` **`+1`** / 较 `v0.20.0` **`+70`**、子断言 **`99.58%`**、非 `encoding` 46 套件 **`93.84%`** / 子断言 **`98.12%`**、**10 套件双 100.0% 满分**、**36 套件 ≥ 90%**、**43/47 套件 ≥ 80%**、单次直跑 **`9m 30s`**，提供 `v0.22.0` 标准 `wpt.fyi` [**`wptreport.json.gz`**](https://diting.aginx.net/wpt/wptreport-v0.22.0-tier-a-47-suites.json.gz)），`/webmcp/` 达 **82/83（98.80%）**，官方 `webdriver/tests/bidi` 达 **`97.6%`（5,539/5,674，全球第 1）**，四重 Realm 隔离世界对齐，**全量 WebCrypto 与 SRI 收敛至 BoringSSL（`btls-sys`），退役 19 个 RustCrypto 直接依赖且 `WebCryptoAPI` 保持 `338/338`（100.00%）满分**，**`Cargo.lock` 再瘦身至 `413` 个包（较 `v0.21.0` `-45`、较 `v0.20.0` `-75`、`0` 运行时重复 crate，发布体积 `126.33 MiB`）**，WebStone Headless L2 **181/181** & Playwright **133/133**，Round 3 全仓安全/UB 审计 **50/50** 清零
- **硬件 GPU 2D / Canvas 2D（`--features gpu`）+ Rust 1.101.0 · Edition 2024 · V8 15.8**：阶段 B2 `wgpu` Metal/Vulkan/GLES/DX12 渲染管线在 1080p 毛玻璃压测下达 **`10.08 ms`（100–111 FPS，快 CPU 14.56×）**、全分辨率 Canvas 2D 压测 **`4.4 ms/帧`（快 4.91×、`diff_px_gt8 = 0`）**；配套阶段 A+ 多核瓦片光栅、免起服务单次 CLI（`markdown`/`html`/`extract`/`screenshot`/`pdf`/`links`/`search`/`eval`）、`npx -y @yinnho/diting` 与 Generative UI（`ui-check` / `preview` / UDS+SHM 合成器）

<details>
<summary><strong>详细版本工程更新记录（v0.16.2 – v0.22.0）</strong></summary>

- **W3C WebDriver BiDi `97.6%` 跃居全球第一、WebMainBench `81.82` 自测、Speedometer 3.1 突破 `3.05`（`723.7 MB` RSS）、全栈 BoringSSL 归一瘦身至 `413` 包与 10 套件双 100% WPT（`v0.22.0`）**：
  - **原生 W3C WebDriver BiDi 登顶 `97.6%`（`5,539 / 5,674`，较 `v0.21.0` `+4.6 pp` / `+261`，74/74 分片、0 报错、0 分片超时、`123.08s`，`WDSPEC_TIMEOUT=10` 对齐上游 `wpt.fyi` `# META: timeout=long`）——全球第一**：超越 **Chrome 159 稳定版（`96.0%`，`5,226/5,444`）**、**Firefox 162 稳定版（`95.6%`，`5,220/5,461`）** 与 **Safari 27.3 稳定版（`0.0%`，`0/3,648`）**，覆盖全部 9 大域（`errors` `2/2` 100.0%、`browser` `314/314` 100.0% 全 5 分片满分、`input` `735/736` 99.9%、`storage` `345/348` 99.1%、`script` `1,296/1,325` 97.8% [`add_preload_script` 123/125、`call_function` 598/601、`evaluate` 439/445]、`browsing_context` `1,252/1,287` 97.3% [`print` 137/137 100%、`load` 19/19 100%、`dom_content_loaded` 12/12 100%、`navigation_committed` 25/25 100%、`navigation_failed` 14/14 100%、`navigate` 120/121 99.2%、`reload` 41/42 97.6%]、`session` `127/132` 96.2% [`capabilities` 12/12 100%]、`network` `1,379/1,437` 96.0% [`set_cache_behavior` 27/27 100%、`continue_response` 212/212 100%、`add_data_collector` 65/65 100%、`continue_with_auth` 45/45 100%]、`log` `89/93` 95.7%；即使按更严格的 6s 超时上限扣除 7 条上游 `# META: timeout=long` 的 `reload/wait.py` 用例，依然达到 `97.5%`）。
  - **WebMainBench 545 页真实浏览器 + 官方打分器自测飙升至 `81.82`（`545/545` = `100.0%` OK）**：较 `v0.21.0`（`75.28`）再升 **`+6.54`**、较独立第三方 WebStone `v0.18.2`（`67.53` 第 1 名）升 **`+14.29`**、领先第 2 名 Moli（`55.53`）**`+26.29`**——`text_edit 73.83`、`code_edit 92.31`、`table_edit 82.43`、`table_TEDS 72.72`、`formula_edit 87.80`，p50 `108.1 ms`（*本机自测，与维护者独立跑出的 WebStone `v0.18.2` `67.53` 第 1 名分口径列示*）。
  - **Speedometer 3.1 突破 `3.05`（较 `v0.21.0` `+22.5%` / 较 `v0.20.0` `+108.9%`）且峰值 RSS 压至 `723.7 MB`**：落地原生 V8 `ObjectTemplate` `HTMLCollection`/`NodeList`、批量 `innerHTML`/`DOMParser`、持久 iframe 匹配索引与 Taffy `calc()`——3 轮 Speedometer 3.1 由 `2.49`（`47.6s`）升至 **`3.05`**（`37.55s`），峰值 RSS 降至 **`723.7 MB`**（较 `v0.20.0` `1,868.9 MB` 降 **`-61.3%`**，不足同机无头 Chrome `1,548.3 MB` 的一半），`TodoMVC-jQuery` 提速 **`-31.0%`**（`1,117 → 771 ms`）、`TodoMVC-Lit-Complex-DOM` 提速 **`-17.6%`**（`753 → 621 ms`）。
  - **BoringSSL 加密归一与依赖极简瘦身（`Cargo.lock` 仅 `413` 包，较 `v0.21.0` `-45`、较 `v0.20.0` `-75`）**：全量 WebCrypto 与 SRI 统一收敛至 **BoringSSL（`btls-sys`）**，退役 **19 个 RustCrypto 直接依赖**（`aes`、`aes-gcm`、`cbc`、`ctr`、`sha1/2/3`、`hmac`、`hkdf`、`pbkdf2`、`rsa`、`p256/384/521`、`ed25519-dalek`、`x25519-dalek`、`signature`、`pkcs8`、`ecdsa`），上游 **`WebCryptoAPI 338/338`（100.00%）**全量零回归通过；运行时多版本重复 crate 保持 **`0`**，发布单二进制体积 **`126.33 MiB`**（`132,466,000 bytes`，`aarch64-apple-darwin`，`--features stealth,screenshot`）。
  - **47 套件官方上游 WPT Tier-A 稳居 `94.54%`（`9,671 / 10,229`、10 套件双 100% 满分、子断言 `99.58%`、`9m 30s`）**：`compression` 恢复 `38/38`（100.0%，`+1`）、`resource-timing` 升至 `159/169`（94.1%，`+1`），非 `encoding` 46 套件达 **`93.84%`**（`8,367 / 8,916`、子断言 **`98.12%`**），后续修复 `22e718f2` 已清零唯一一条 `HTMLCollection-as-prototype.html` 回归（最终发布二进制实测 `dom/collections/` `12/12 = 100%`、`60/60` 子断言；全量总分严格维持未调整的 `9,671 / 10,229` 以对齐可审计报告 [`wptreport-v0.22.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.22.0-tier-a-47-suites.json.gz)）。

- **47 套件 WPT `94.54%`（`+69`）、W3C WebDriver BiDi `93.0%`（74/74 分片 0 报错）、WebMainBench `75.28` 自测、Speedometer 3.1 `+70.5%` / `-60.0%` 内存与净减 30 个外部依赖（`v0.21.0`）**：
  - **原生 W3C WebDriver BiDi 跃升 `93.0%`（`5,278 / 5,674`，较 `v0.20.0` `+4.8 pp`，74/74 分片、0 报错、0 分片超时、`194.9s`）**：完整落地弹窗、下载行为与事件（`setDownloadBehavior 41/41`、`downloadWillBegin 8/8`、`downloadEnd 11/12`）、`fromCache`、`fileDialogOpened`（`14/15`）、录屏推流（`startScreencast 52/54`、`stopScreencast 7/7`）、`historyUpdated`（`15/15`）、`locateNodes`（`205/206`）、`input.performActions`（`659/659`）以及无死锁 `navigationStarted`（`27/29`）/ `navigationFailed`（`12/14`），覆盖全部 9 大域（`errors 100.0%`、`input 99.9%`、`browser 99.4%`、`storage 99.1%`、`log 95.7%`、`network 94.0%`、`script 93.9%`、`session 90.2%`、`browsing_context 84.0%`）。
  - **47 套件官方上游 WPT Tier-A 冲上 `94.54%`（`9,670 / 10,229`，较 `v0.20.0` `+69`，子断言 `99.58%`，`9m 48s`）**：非 `encoding` 46 套件升至 **`93.83%`**（`8,366 / 8,916`、子断言 **`98.13%`**），由 HTML Sanitizer / 流式 HTML 解析、`<selectedcontent>`、ARIA 反射、`v8::Private` `dataset`、CSP3 DCL 扫描、Fetch 与 ResourceTiming 驱动（`html/dom +15` 至 68.7%、`domparsing +14` 至 76.8% / 子断言 93.1%、`dom +11` 至 89.2%、`forms +10` 至 84.2%、`interactive-elements +7` 至 87.5%、`CSP +4` 至 97.7%、`fetch/api +4` 至 96.7%、`resource-timing +4` 至 93.5%、`encoding +1` 至 99.3%；全量无调整 `9` 套件 100% [`compression` 遇 1 次 `wptserve` 瞬时超时 `37/38`，单独复测 `38/38`]、`36 ≥ 90%`、`43 ≥ 80%`）。可审计报告下载：[`wptreport-v0.21.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.21.0-tier-a-47-suites.json.gz)。
  - **WebMainBench 545 页真实浏览器 + 官方打分器自测 `75.28`（`545/545` = `100.0%` OK）**：引入原理化正文提取、表格回退与 pre-JS 抢救机制，综合分较独立第三方 WebStone `v0.18.2`（`67.53` 第 1 名）再升 **`+7.75`**、高于第 2 名 Moli（`55.53`）**`+19.75`**——`text_edit 71.85`、`code_edit 91.94`、`table_edit 70.70`、`table_TEDS 54.11`、`formula_edit 87.82`，p50 `103.5 ms` / 均值 `337.7 ms`（*本机自测，与维护者独立跑出的 WebStone `v0.18.2` `67.53` 第 1 名分口径列示*）。
  - **Speedometer 3.1 提速 `+70.5%`（`2.49`）且峰值 RSS 暴降 `-60.0%`（`747.8 MB`）**：根治 iframe GC 驻留泄漏，并将非主文档命名同步、`<selectedcontent>` 与 Shadow DOM 脚本扫描收口为 `O(1)` 快路径——3 轮 Speedometer 3.1 由 `1.46`（`83.64s`）升至 **`2.49`**（`48.09s`），峰值 RSS 由 `1,868.9 MB → 747.8 MB`（不足无头 Chrome `1,548.3 MB` 的一半），`Editor-CodeMirror` 提速 **`10.05×`**（`1,142.8 ms → 113.7 ms`）、`Perf-Dashboard` 提速 **`4.57×`**（`3,956.5 ms → 866.6 ms`）。
  - **引擎依赖瘦身、二进制段优化与稳定性加固**：`Cargo.lock` 净裁 **30 个外部包（`488 → 458`）**，默认 `stealth,screenshot` 发布包实现 **`0` 运行时多版本重复 crate**；升级 `axum 0.7 → 0.8` 并在 `tokio-tungstenite 0.30` 上以约百行原生代码实现 RFC 6455 WS 升级；退役 `deno_error`（100% 脱离 `deno_*`）、`unic-ucd-ident`（`diting_urlpattern` 迁至 ICU4X `icu_properties 2.4`）、`urlencoding`、`futures` 与未使用的 `tower-http/cors`；将 macOS `8.84 MiB` 静态数据段迁入 `__TEXT,__const`（`__DATA_CONST -78.2%`：`11.33 → 2.47 MiB`）；抽离静态 `mcp_tools.json`（`-110 KiB __text`）；修复 CSP `<img onerror>` 递归风暴与 CLI 退出 `atexit` 竞态（`_exit`）；并落地 UI 合成器 `object-fit`/Flex `<img>` 裁剪、48 MiB 异步图像解码 LRU、内联 `<svg>` `currentColor` 与软 Watchdog 隔离。

- **原生 W3C WebDriver BiDi（官方 WPT `88.2%`）、阶段 B2 Metal/Vulkan GPU（`14.56×`）、W3C WebMCP（`ToolExecutionError` + `ToolSource.ready`）、47 套件 WPT `93.86%` 跑进 `9m 29s` 与免起服务 CLI（`v0.20.0`）**：
  - **原生 W3C WebDriver BiDi（官方上游 WPT `webdriver/tests/bidi` 实测 `4,916+ / 5,573` = `88.2%`）**：与 REST/CDP/Classic 共用 `:8089`，支持独立 `GET /session` 与 Classic `POST /session`（`webSocketUrl: true`）无缝升级交接，完整覆盖 8 大 BiDi 域（`errors` `100%`、`storage` `99.1%`、`input` `96.7%`、`network` `92.3%`、`script` `91.0%`、`browser` `90.8%`、`session` `88.6%`、`log` `86.0%`、`browsingContext` `70.8%` / `locateNodes` `99.0%`），零 `unsafe`、按上下文 FIFO + 暂停快车道解死锁、子 iframe 全域路由、`network.setExtraHeaders`、`network.*DataCollector`、`browser.{getClientWindows,setClientWindowState,setDownloadBehavior}`、完整 `RemoteValue`（`shadowRoot`/`children`/`internalId`/generator/proxy）、免受页面 CSP 拦截的 `evaluate`/`callFunction` 以及 UAX #29 / PUA `input.performActions`。
  - **阶段 B2 硬件 GPU 渲染管线（`--features gpu`）+ 阶段 A+ 多核 CPU 瓦片光栅**：基于 `wgpu` 覆盖 macOS Metal / Linux Vulkan·GLES（Turnip/Panfrost/Mesa）/ Windows DX12，引入半分辨率大半径模糊、多脏区单提交合批、常驻 GPU Surface 与常驻 GPU Canvas 2D + 惰性 `Path2D`（1080p 毛玻璃 **`10.08 ms` / 100–111 FPS，快 CPU 14.56×**；Canvas 2D 10,320 图元 **`88 ms`，快 4.91×**；多脏区 DOM 游戏 **`4.88 ms`**；`diff_px_gt8 = 0` 像素对齐）；同步落地阶段 A+ 多核并行瓦片与多脏区合批（Pixel 5 真机均帧 `95.4 ms → 31.0 ms`）。
  - **W3C WebMCP 前沿草案追平（标准 `82/83` = `98.80%`、含 tentative `103/116`）**：原生实现 `ToolManager`（`window.toolManager`）、`ToolSource` 与 PR `#440` `ToolSource.ready`（含 `waitForToolsUntil` 重叠计数与仅 ready 变更时的 `FrozenArray` 引用保真）、`Tool.prototype.execute()`（JSON 与结构化克隆双路径）及 `[Exposed=Window, SecureContext, Serializable] ToolExecutionError : DOMException`（官方 tentative `27/27`、跨域 `10/10`、structured `27/27`、Worker `messageerror` 隔离）。
  - **47 套件官方上游 WPT Tier-A 冲上 `93.86%+` 且全量耗时砍进 `9m 29s`（`-34.8%`）**：通过数升至 **`9,601+ / 10,229`**（子断言 **99.46%**、`43/47` 套件 ≥ 80%），超时直降 **`-55.3%`（`123 → 55`）**，`websockets` 跃升至 `732/751`（`+154`）、`content-security-policy` `929/955`（`+15`）、`html/semantics/interactive-elements` `88/104`（`+4`）。
  - **免起服务单次 CLI、`npx @yinnho/diting` 与 Generative UI**：新增 `diting markdown|html|extract|screenshot|pdf|links|search|eval` 单次直出命令、`@yinnho/diting` npm 启动器、`diting ui-check` / `diting preview` / UDS+SHM 通用 UI 合成器、HTML5 鼠标拖拽与实时 WebSocket 局部脏区接管。

- **Rust 1.101.0 + Edition 2024 + V8 15.8（Chrome 158）、官方 WPT Tier-A 冲破 `92.40%`（`+445` 题、提速 `21.9%`）、5.25× SPA 提速与 Playwright 非阻塞点击/文件选择器（`v0.19.0`）**：全仓 15 个自研 crate 升级至 **Rust 1.101.0** / **Edition 2024** / Cargo `resolver = "3"` 并开启零本机路径泄露的 `trim-paths = "object"` 发布构建；内置 JS 引擎直升 **`rusty_v8 158.1.0`**（**V8 `15.8.62.23` / Chrome 158**，全仓 3,746 条测试零回归一次全过）；落地 Rust 1.101 性能波次与布局/DOM 热点优化，实测 **Tailwind 4K** `570.6 ms → 108.7 ms`（**5.25×**）、**`dispatchEvent` 5K** `192.63 ms → 19.25 ms`（**10.0×**）、**`getComputedStyle` 1500** `39.75 ms → 15.75 ms`（**2.52×**）、**Reflow 5×** `108.4 ms → 67.5 ms`（**-37.7%**），冷启动 `77.0 ms`、视口 PNG 截图 `11.3 ms`；47 套件官方上游 WPT Tier-A 单次实测跃升至 **9,394 / 10,167（92.40%，较 `v0.18.4` +445 题、全 47 套件零回归）**、子断言 **99.43%**（不含 `encoding` 46 套件达 **91.36%**，**11 套件 100% 满分** 新增 `workers` 236/236 与 `cors` 25/25，**36 套件 ≥ 90%**、**41 套件 ≥ 80%**），同时全量耗时再降 **-21.9%** 至 **14m33s**（`872.8s`）并提供标准 `wpt.fyi` `wptreport-v0.19.0-tier-a-47-suites.json.gz` 下载；收口主世界 / CDP 隔离世界 / 子 `<iframe>` / Worker 四重 Realm 膜不变量并加入 `scripts/gate_realm.py` CI 静态门禁；修复真实浏览器兼容细节（iframe `setPointerCapture` 坐标映射与 `screenX`/`screenY`/`movementX`/`movementY`、真实 `performance.timing` 耗时差值、WebGL2 `readPixels`/`toDataURL`/`MAX_*` 参数及 Chrome 兼容 `Browser.getVersion().product`）；加固 Playwright/CDP 导航链路——原生 `diting#g:fcQueue` 文件选择器抽取 + `<input type="file">` 点击激活、有界解析器媒体加载（`MAX_CONCURRENT_PARSER_MEDIA = 12`），以及 25ms 延迟链接导航窗口确保点击后的 `CallOn`/`ReleaseObject`/`Page.enable` 不被慢速导航阻塞（`books.toscrape.com` 点击从 `11.9s 超时` 降至 `58–86 ms`；WebStone Headless L2 **181/181**、L1 `raw_cdp` **374/375**、Playwright **133/133**）

- **三层 CSSOM / 重型 SPA 性能重构（实测提速 36%–76%）、`diting setup` 一键 MCP 接入与标准 `wptreport.json` 导出（`v0.18.5`）**：清零重型 SPA 渲染热路径中的三处平方/立方级样式表扫描——将 `@font-face` 规则缓存上限由 `64` 扩至 `1024` 并引入零拷贝 `Cow` 剔除与无未加载字体短路；以样式表级 `SheetPropsStamp` 缓存、原生 `LayoutStyleHost` 直读快路径、文档级共享 `baseRegSnap` 与 `O(1)` 零时长退出替换逐元素 `@property` 全树级联和 `CSSTransition` 全量冲刷（同步拆分 `anim_trans_flush.rs`）；用原生 `LayoutStyleHost` 直读替换 `offsetParent`、fixed 包含块与平滑滚动检查中的无条件 JS `styleSheets/cssRules` 全表遍历——实测将重型现代框架站耗时压低 **36%–76%**（`primevue.org/virtualscroller/` 从 `45s 超时` 降至 `10.3–11.7s`、`videojs.com` `39.0s → 9.3s`、`vant` `34.6s → 11.0s`、`falabella` `39.2s → 15.3s`，0 次 Watchdog 触发，675 条 CSS/CSSOM-View WPT 用例零回归）；新增 `diting setup <客户端>`（支持 `--list` / `--dry-run` / `--print`）一条命令自动写入 Claude Code / Claude Desktop / Cursor / OpenCode / Windsurf / VS Code / Codex CLI 7 大客户端 MCP 配置；为 `tools/diting-wpt-runner` 新增标准 `wpt.fyi` / `wptrunner` `--wptreport` JSON 导出并上线 47 套件 `v0.18.4` 全量报告（10,167 条用例）
- **官方 WPT Tier-A 冲破 `88.02%`（`+486` 题、提速 `19.7%`）、Round 3 全仓安全质量加固（Waves Q–T 50/50 清零）与 SVG `<img>` 光栅化（`v0.18.4`）**：47 套件官方上游 WPT 单次实测跃升至 **8,949 / 10,167（88.02%）**、子断言 **99.33%**（**9 套件 100%** 含 `url` 79/79、**29 套件 ≥ 90%**、**37 套件 ≥ 80%**），同时全量运行耗时从 `23m12s` 压至 **18m38s（-19.7%）**；一次性清零全部 11 项 P0 严重缺陷（`NodeList` 独占 V8 InternalField 计数、顶层/Worker `swCspMeta` 与 `BroadcastChannel` 彻底迁入 `v8::Private`、封堵 3 条跨域/沙箱 `<iframe>` 逃逸路径、加固 HTTP/1.1 宽松解析并删除 `unsafe HeaderValue`、为 `foreground::drain` 加 Watchdog 哨兵、修复 `Server-Timing`/`::first-letter` UTF-8 切片、封死 SVG `<use>`/深度与 CSS `unit_cycles`/`rewrite_host_has`/`light-dark()` 栈溢出与指数爆炸）；清零全部 24 项 P1（`fetch`/iframe/`<object>` 私有 CSP 槽、ESM 每跳 CORS/CSP、`DeferredDns` fail-closed SSRF 守卫、全局 `AtomicU64` 匿名源分区、`SharedWorker` 重连前 CSP 与并发去重、`IO`/`RO` 复用与防泄漏、`CSSStyleDeclaration.item()` 原型保护、流式 `O(N)` XHR 拼接与重复解析器单栈归一）；落地全部 15 项 P2（`diting_download` 逐段防符号链接、空白弹窗与持久化 SW 继承 CSP、Worker 重定向 `worker-src`、`flow http` 备路超时重置、`/fetch` `tables: true` 延后至 SPA settle、32 MiB `last_document_binary_body` 空闲释放、RAII `IN_SCRIPT_TT_REWRITE` 与 Watchdog `tc_reset_safe!`、SVG hit-test 树序决胜与矩阵逆变、`O(1)` 内联包装展开、10 个热点大文件拆至 1,252 行以内并下沉 CDP `popup_opener` 至原生 Rust、补齐默认特性 CI 矩阵）；并支持 SVG/`data:` `<img>` 直接光栅化与作者透明/无边框表单控件绘制
- **大型 ES Module 图、CDN 跨域 `Origin` CORS、`disable_css`/`wait_ms` 与 iframe HTML 序列化增强（`v0.18.3`）**：将 ES Module 加载器并发上限由 `64` 提至 `1024`（配合 24 并发信号量限流），消除 Vite/Nuxt/Astro 大型路由分包 `Too many concurrent in-flight module fetches` 报错；为跨域 CDN 模块图及预加载补齐文档级 `initiator_override` 与动态 `<link rel="modulepreload">` 的规范 CORS 模式（`"cors"`/`"same-origin"`）；按导航总预算自适应缩放默认 `script_deadline_ms`（`6s–14s`），并让 `domcontentloaded`/`load` 严格兑现显式 `wait_ms`；为 `/fetch` 与 `diting_fetch` MCP 新增 `disable_css` 与 `wait_ms` 参数（跳过外部样式下载并立即派发 `load` 避免样式分包 Promise 挂死，532 题 LexBench Web Fetch v5.0.0 超时直降 67% `12 → 4`，文章与挑战页均耗时下降 37%–61%）；`format="html"` 下的 `FrameInlineMode::Srcdoc` 补齐 `srcdoc` 转义与嵌套安全降级正文，兼顾 HTML5 解析器与 DOM 文本遍历器
- **多会话 `SharedIsolate` 彻底隔离、CSSOM 自定义属性百倍提速与 Flow 引擎稳定性修复（`v0.18.2`）**：按 DOM 变更纪元缓存 `getComputedStyle()` 自定义属性键列表（将拼多多等含 1,831 个 `:root` CSS 变量的商家页从 `O(N²)` 降至 `O(N)`，提速 104×–125×、根治登录白屏）；彻底修复 `SharedIsolate` 跨上下文泄漏——包括 7 处原生 WebIDL 微任务入队 / `EventTarget.dispatchEvent` 检查点，以及将 isolate 级 V8 `foreground::drain`（`FinalizationRegistry` / 异步 Wasm）移出兄弟 `ActiveRealmGuard` 并按当前 `v8::Context` 解析 `RealmSlots`/`OpState`（多商家并发共享单 Isolate `TypeError: Illegal invocation` 从 136/2s 清零）；`wait(predicate)` 改走宿主编译 IIFE 绕开页面严格 CSP `EvalError`（`x.com` / `youtube.com` 全通）；`op: "http"` 接入 `diting_net::hedge` 动态代理竞速与故障切换（与 `/fetch` 对齐）
- **Phase 12 官方上游 WPT 兼容突破（`83.24%` / `8,463 / 10,167`）与短页面正文去噪（`v0.18.1`）**：47 套件官方上游 WPT 单次无剔除实测跃升至 **83.24%**（较 `v0.16.0` **+207**、较 `v0.18.0` **+338**、较基线 **+4,001**），子断言突破 **99.08%**（`1,455,395 / 1,468,962`），不含 `encoding` 的 46 套件首次突破 **80.89%**，**8 套件 100% 满分**（新增 `compression` 38/38、`fetch/data-urls` 5/5）、**16 套件 ≥ 90%**（`IndexedDB` 92.6%、`webmessaging` 92.3%、`cors` 92.0%、`xhr` 91.7%）、**29 套件 ≥ 80%**（`content-security-policy` 85.1% [+40]、`dom` 83.3% [+28]、`css/selectors` 83.2%、`workers` 89.8% [+10]、`domparsing` 60.8% [+15]、`cookies` 63.1% [+12]）；补齐严格 XML 片段解析（`innerHTML`/`createContextualFragment`）、跨 Realm `Proxy.revocable` / `EventTarget` / `NodeIterator` / `window.event` 语义、HTML §2.6.9 `nonce` 隐藏后的统一 `DomTree::effective_nonce` 校验，以及短页面主内容提取去噪（剥离 `<header><nav>`/`<footer>` 站点 chrome 同时保护 CTA 行与卡片链接）
- **真实每 iframe 独立 `v8::Context`、Waves A–P 单栈安全收敛与真实 SPA 兼容突破（`v0.18.0`）**：淘汰 `with(__scope)` 提升，为每个 iframe 分配独立 `v8::Context` Realm（独立全局/CSP/关闭自动回收）；完成 Waves A–P 十六轮安全、内存与单栈收敛（Fast API/V8 FFI/RefCell 借用门禁、CDP/iframe/Worker/SSRF 边界隔离、V8/ESM/Worker/HTTP/PDF/截图单栈归一、`GOD_FILE_GRANDFATHER` 与 `R1B_EXCEPTIONS` 双清零、Windows `current_rss_bytes`）；实测根治多类生产级 SPA 问题——补齐 `iframe`/`DOMParser` `replaceChild` 与真实 `DocumentType`、清理 345 个 WebIDL 接口 / 1,939 个非构造原型方法的多余 `.prototype`（根治小红书微前端 Proxy 沙箱 `Illegal invocation`）、对齐 WAAPI `getComputedStyle().transform` 的 `matrix(...)` 序列化 / 消除 `currentcolor` 栈溢出递归 / 补齐 `cubic-bezier` 二分求根（X `x-web` `x-client-transaction-id` 100% 字节对齐，发评刷新后稳定落库）、保留无 parser `<script type="module">` 页面的 `<link rel="modulepreload">` 预加载并按规范 UTF-8 解码、以及为交互会话挂载会话隔离的 8 MiB `HttpCache`
- **三波架构深度加固、HTTP 导航收敛、跨域 iframe SSO 与静态 `x86_64-unknown-linux-musl`（`v0.17.1`）**：彻底封死 Worker 栈/堆保护与 UTF-8 切片崩盘面；拆解 `SharedIsolate` 跨窗连坐（按 `(ThreadId, realm_id)` 归因、独立 `DNS_RUNTIME`、共享同步 XHR 池、账号/WebDriver 分区与匿名 Cookie Jar 隔离）；事件循环/定时器迁入纯 Rust 原生 `BinaryHeap` 内核 + `O(ready)` `OpDriver` + 游离 DOM `Weak` 生命周期；`cache.db` 与 `localStorage/` 自治理上限；CDP 消除 29 处 `node_dom.js`/`AX_JS` 重复编译并改走原生 `_OPS` 通道，导航 CSS `@import` 全流水线化，分离 `structure_epoch` 消除纯绘制伪状态触发布局重算，解除 iframe 128-key 截断至 4,096；修复表单提交跳转窗口期 `/eval` 裸 400 与跨域 iframe SSO 请求头（快手磁力引擎与小红书千帆实测全通），并新增零依赖纯静态 `x86_64-unknown-linux-musl` 五平台发布包（兼容 CentOS 7 / Ubuntu 22.04 / Alpine）
- **纯原生 V8 内核重构与 7×24 多会话生产级加固（`v0.17.0`）**：理顺引擎依赖分层为纯 V8 `diting_runtime` + 原生 `diting_webidl`，全面切换 InternalField DOM 包装器、`NativeArena<T>` 与 `v8::Private` 槽位（清零业务 WeakMap、`_nid`/`_domRaw` 转发桥与内嵌 JS 胶水）、零 JSON WebIDL op 与收敛至 39 方法的 `LayoutStyleHost`，自研 `unsafe` 从 `260` 压降至 `93`（100% 标注 `SAFETY` 契约）；新增重启单调会话编号水位线、按 Tokio Runtime 隔离 HTTP/2 连接池（根治多会话跨 worker 串扰/卡死）、`__Host-`/`host_only` 无损 Cookie 与 `<script>` 执行前原生 Web Storage 恢复、单次原生 RPC 持久化与并发关机刷盘，并默认放开自托管单会话/单域名限频（`DITING_SESSION_PAGE_LIMIT=0`、`DITING_DOMAIN_RATE_PER_MIN=0`，均可按需开启）

  ![Diting v0.17.0 纯原生 V8 内核重构与 32 项旧债清零实测图：getComputedStyle 快 12.99×、DOM 1500 快 6.56×、TreeWalker 快 5.40×、600 控件 /state 快 5.15×、XPath 快 4.82×、3 真实 SPA CPU -53.5% / 墙钟 -46.4%；56→0 JS 胶水、125→0 WeakMap、104→0 JSON 桥、260→93 自研 unsafe。](web/charts/fig7-v0170-kernel-overhaul-zh.png)
- 出可用文本比 headless Chrome **快 5.4× ～ 7.6×**（同 20 页同网络自测：好网络 p50 532 ms vs 4,053 ms；弱网络 p50 2,192 ms vs 11,854 ms）
- **冷启动物理内存仅 7.1–7.2 MB（11.8–11.9 MB RSS、12 线程），并发单会话边际增量压至 +3.74～5.00 MB（`v0.16.3`）**：通过 V8 指针压缩（`v8_enable_pointer_compression`）、`mimalloc`（macOS 启用 `v2+override`、Linux/Windows 为 `v3`）、空伪元素与懒绘制布局裁剪、单线程 Watchdog 调度器与 `1 Isolate → N Contexts` 池化（`DITING_CONTEXTS_PER_ISOLATE` 默认 `4`，高密度可设 `8`），**10 路并发 V8 会话整进程仅 67.5 MB（`K=4`）/ 56.2 MB（`K=8`）**（单会话边际 `+5.00 MB` / `+3.74 MB`），全关 10 会话回落至 **14.9–15.3 MB（-92.7%）**；完整 3,077 节点重型 GitHub SPA 加载占 **84.9 MB**（峰值 `111.8 MB`），连续 4 个重型 SPA 关闭后稳定平直在 **22.8–25.0 MB**（对比 Lightpanda 1.0.9 关闭后残留 **51.1–60.3 MB**，Chrome 为**每页** ~2 GB）
- **重型公网 SPA 提速 3×–10×、零 Watchdog 卡死与纯 Rust 视频元数据（`v0.16.2`）**：根治 `IntersectionObserver` 微任务活锁与 `var()` 选择器空转（B 站/腾讯网/网易/知乎 0 次 watchdog 挂死、导航快 3×–10×），会话与 Flow 导航支持 `wait_until`（`domcontentloaded` / `load` / `networkidle`），统一 `DITING_PROXY` 与标准 `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` 路由，`/fetch` 传输失败返回标准 HTTP `502`/`504`（含 `error_kind`），并用零依赖纯 Rust 解析 MP4/MOV/WebM 容器头直供 `HTMLVideoElement`/`HTMLAudioElement`（支持 `blob:`/`data:`/`<source>`、`TimeRanges` 与 `seeking`/`seeked`）
- 相比传统「CDP 截图 + DOM 快照循环」，多步交互任务**节省 92.0% 模型上下文 Token**
- Chrome 的 dump-DOM 有 5/40 次连 DOM 都出不来，我们 **0 次硬失败**

</details>

| 内存占用实测（`v0.16.3`，macOS `vmmap` PhysFP / RSS，release 二进制，`DITING_EPHEMERAL=1`） | 优化前（`v0.16.0`） | `v0.16.3`（`K=4` 默认） | `v0.16.3`（`K=8` 高密度） | 降幅 |
| --- | ---: | ---: | ---: | --- |
| **冷启动空载（0 session）** | 32.5 MB（58.3 MB RSS） | **7.2 MB**（11.9 MB RSS，12T） | **7.1 MB**（11.8 MB RSS，12T） | **-78.0% PhysFP** |
| **3 并发 V8 会话** | 47.5 MB（20T，Batch 1） | **29.3 MB**（18T） | **29.3 MB**（18T） | **-38.3%** |
| **5 并发 V8 会话** | 70.5 MB（22T，Batch 1） | **42.9 MB**（19T） | **33.3 MB**（18T） | **-39.1% / -52.8%** |
| **10 并发 V8 会话** | 125.0 MB（164.1 MB RSS，26T） | **67.5 MB**（117.9 MB RSS，20T） | **56.2 MB**（104.6 MB RSS，19T） | **-46.0% / -55.0%** |
| **单会话边际增量（1 → 10）** | +11.0 MB / 会话 | **+5.00 MB / 会话** | **+3.74 MB / 会话** | **密度提升 2.2× – 2.9×** |
| **全关 10 会话后残留** | 203.9 MB（`v0.16.0`） | **14.9 MB**（16T） | **15.3 MB**（16T） | **-92.7% / -92.5%** |
| **完整重型 GitHub SPA（3,077–3,186 节点）** | ~218 MB（优化前 `201.2 MB`） | **84.9 MB** → 关闭 **23.7 MB**（峰值 111.8 MB） | **90.3 MB** → 关闭 **22.8 MB**（峰值 116.3 MB） | **在跑 -61.1% / 较 `v0.16.2` -57.8%** |

*同机同网 4 个真实重型 SPA 连续实测对比 Lightpanda `1.0.9`（顺序 `open → load → close`，macOS `vmmap` PhysFP；口径说明：Lightpanda 无 CSS/布局/字体/纯 CPU 截图引擎且仅支持单 BrowserContext，Diting 含完整 CSS/布局/截图引擎并验证 10 路隔离上下文）：*

| 真实重型 SPA（连续测试，`K=4`） | Diting `v0.16.3` 加载 / 耗时 / DOM | Diting 关闭后 PhysFP | Lightpanda `1.0.9` 加载 / 耗时 / DOM | Lightpanda 关闭后 PhysFP |
| --- | ---: | ---: | ---: | ---: |
| `github.com/yinnho/diting` | **84.9 MB** · 12.65s · 3,077 节点 | **23.7 MB** | 60.3 MB · 4.36s · 3,059 节点 | 38.7 MB |
| `bilibili.com` | **75.8 MB** · **2.78s** · **1,443 节点** | **23.6 MB** | 63.5 MB · 10.12s（慢 `3.6×`） · 624 节点 | 57.6 MB |
| `zhihu.com` | **117.6 MB** · **3.35s** · 236 节点 | **24.8 MB** | 94.4 MB · 5.80s（慢 `1.7×`） · 229 节点 | 60.3 MB |
| `juejin.cn` | **81.2 MB** · **2.52s** · **605 节点** | **25.0 MB** | 52.9 MB · 13.23s（慢 `5.3×`） · 8 节点（白屏） | 51.1 MB |

*通过 `DITING_CONTEXTS_PER_ISOLATE=1` 可一键切回严格 1:1 Isolate 隔离，设为 `8` 可获更高多标签密度；池内每个 Context 均保持独立 `globalThis`、`document`、存储与显式 `v8::MicrotaskQueue`。*

<p align="center">
  <img src="web/charts/fig12-agent-browser-scorecard-zh.png" width="840" alt="自托管 Agent 浏览器实战总榜：Diting v0.18、Crawl4AI、Lightpanda、Chrome/Playwright、Firecrawl、Browser Use 在冷启动内存、多标签并发密度、Token 省耗、网页兼容、部署体积与内置协议 6 项硬指标横向打分。">
</p>

Agent 的总成本 = 信息引擎效率 × 模型效率。这里是引擎那一半。

## AI Agent 端到端四维基准与 WebMCP 实测（`v0.15.0`，一键可复现）

零 npm 依赖，本机 5 秒内即可复现（`node bench/agent-e2e/run_agent_bench.mjs --suite core` 与 `node examples/webmcp-demo/benchmark_vs_dom.mjs --rounds 5`）：

| Agent E2E 四维基准（10 项多步真实形态任务） | Diting 原生信息引擎原语 | CDP 截图 + DOM 循环 | 引擎层代际差异 |
| --- | ---: | ---: | --- |
| **1. 任务完成率** | **10 / 10（100%）** | 10 / 10（100%） | 满分对齐（0 硬失败） |
| **2. 端到端引擎耗时（`p50` / 10 题总计）** | **88.9 ms / 850.3 ms** | 186.8 ms / 1,661.7 ms | **快 1.95×**（尚未计入多轮视觉大模型推理延迟） |
| **3. 常驻内存（冷启动 / 峰值 RSS）** | **43.5 MB / 101.9 MB** | 43.5 MB / 114.6 MB | 单二进制（对比 Headless Chrome 每页 ~2 GB） |
| **4. 模型上下文 Token（10 题总计）** | **1,517 tok** | 18,907 tok | **节省 92.0%（精简 12.5×）** |

- **10 项 Online-Mind2Web 形态任务集（`bench/agent-e2e/`）**：覆盖静态 Tier-0 秒回提取（`1.9 ms`）、SPA 水合提取、多条件商品筛选翻页、登录 Cookie 持久会话、多控件机票预订表单（`<select>` + 输入 + 提交）、异步 XHR `net-watch` 工单捕获、嵌套 `<iframe>` 提取、80 行账单聚合、WebMCP 强类型采购以及 **0 Token** `/flow/run` 确定性重放（`67.7 ms`）。支持 `--chrome /path/to/chrome` 同机对比真实 Chromium 或 `--suite live` 实测 10 个公网真实站点。
- **原生 WebMCP 实战 Demo（`examples/webmcp-demo/`）**：完成同一套「企业 GPU 库存检索 + 采购单提交」双阶段任务，从传统方案的 **14 次往返 / 3 张截图 / 274.3 KB / 3,551 Token**（p50 `309.4 ms`）降至 **3 次往返 / 0 张截图 / 1.8 KB / 470 Token**（p50 `208.8 ms`，**Token 减少 86.8%**），并附带零依赖标准 MCP JSON-RPC 2.0 stdio 桥接器（`mcp_server.mjs`）。

<p align="center">
  <img src="web/charts/fig10-token-cost-lollipop-zh.png" width="760" alt="同样的 10 个 Agent 任务，消耗 1,560 还是 18,918 Token：Diting 原生信息引擎对比 Chrome 159 / Lightpanda CDP 截图+DOM 循环逐题实测（10/10 全通、Token 精简 12.1 倍、Lightpanda 嵌套 iframe 失败）。">
</p>

## 生态兼容性实测（Lexbench 0.4.2）

在完整 1,928 题 [Lexbench-Headless-Browser](https://github.com/lexmount/Lexbench-Headless-Browser)（`0.4.2`）评测集上覆盖原生 CDP、W3C WebDriver Classic、全部 14 个 L1 驱动与工具套件（Playwright、Puppeteer、Selenium、chromedp、rod、chromiumoxide、Ferrum、pydoll、cdp-use、Stagehand、Chrome DevTools MCP、chrome-remote-interface、agent-browser、agent-browser scenarios）及 3 个 L2 Web 平台套件（188 题语义测试）：

| 引擎 | 版本 | 通过 / 总题数 | 通过率 | 数据来源 |
| --- | --- | ---: | ---: | --- |
| [Chrome for Testing](https://googlechromelabs.github.io/chrome-for-testing/) | 155.0.8059.79 | 1,928 / 1,928 | 100.00% | Lexbench 官方表，k=3（2026 年 10 月） |
| [Moli](https://github.com/lexmount/moli) | 1.1.28 | 1,928 / 1,928 | 100.00% | Lexbench 官方表，k=3（2026 年 11 月运行） |
| **Diting** | **0.12.1 (`dab532f4`)** | **1,926 / 1,928** | **99.90%** | **自测，单次运行 k=1，未列入官方表** |
| [Lightpanda](https://github.com/lightpanda-io/browser) | 1.0.1 | 1,569 / 1,928 | 81.38% | Lexbench 官方表，k=3（2026 年 10 月） |
| [Obscura](https://github.com/h4ckf0r0day/obscura) | 0.2.4 | 1,161 / 1,928 | 60.22% | Lexbench 官方表，k=3（2026 年 10 月） |

<p align="center">
  <img src="web/charts/fig11-compat-vs-memory-pareto-zh.png" width="840" alt="网页与自动化生态兼容度（Lexbench 0.4.2）与内存占用帕累托前沿：Diting 独自落在左上黄金象限，零 Chromium 实现 99.9% 对齐，冷启动仅 11.8 MB RSS（较 Chrome 823 MB 省 70 倍）。">
</p>

- **17 / 18 个子集满分 100.00%**：全部 14 个外部 L1 驱动与工具套件（`l1.playwright` 142/142、`l1.puppeteer` 143/143、`l1.selenium` 87/87、`l1.agent_browser_tool` 78/78、`l1.chrome_devtools_mcp` 90/90、`chromedp`/`rod`/`chromiumoxide`/`ferrum`/`pydoll`/`cdp_use`/`stagehand`/`chrome_remote_interface` 全部 92/92、`l1.agent_browser_scenarios`）及全部 3 个 L2 Web 平台套件 `l2.web_platform`、`l2.playwright`、`l2.puppeteer`（`188 / 188`）。
- **`l1.raw_cdp`：373 / 375（99.47%）**，接入原生 V8 Inspector（`Debugger.*` 26/26、`Profiler.*` 11/11、`Tracing.*` 3/3）及原生 Service Worker 运行时（`FetchEvent` 拦截与 `Network.setBypassServiceWorker`）。
- **全量仅剩 2 题**：均硬编码要求 `Browser.getVersion().product` 包含 `"Chrome"`（Diting 坚持诚实自报 `diting/<version>`）。
- *评测口径*：竞品数据引自 Lexbench 当前官方 `0.4.2` 表，官方口径为三次尝试全部通过才算通过（`k=3`）。其中 Moli 1.1.28 为 2026 年 11 月的运行结果（`serve --realtime`）；Chrome for Testing、Lightpanda、Obscura 沿用 10 月 `four_engine_full_20261016b` 的结果。Diting 数据为同一数据集单次全量实测（`diting_dab532f4_full1928`，`seed=official20260709`，`--score-mode independent`，`k=1`，耗时 3 分 17 秒，至 `v0.15.0` 复核一致，二进制由 `cargo build --release -p diting-browser --features screenshot` 构建）。Diting 的运行次数和测试环境与官方 `k=3` 不同，且未列入官方表，因此本表**不构成官方排名**。
- *旧版数据*：Lexbench 10 月报告中 Moli 1.1.17 为 1,795 / 1,928（93.10%），该成绩已被 Moli 1.1.28（100.00%）取代，不作为当前对比。

## Web 平台兼容、多 Isolate 可抢占 Worker、WebMCP 与正文提取

- **官方上游 `web-platform-tests` Tier-A 47 套件核心集（`@ 632168c802`，10,229 条可执行 testharness 用例——聚焦核心 Web 平台能力的 47 套件子集，非完整数万文件上游 WPT；通过 [`tools/diting-wpt-runner/`](tools/diting-wpt-runner/) `--upstream-wpt` 原生发现直跑，完整 47 套件明细见 [`tools/diting-wpt-runner/SCORECARD.md`](tools/diting-wpt-runner/SCORECARD.md)）**：`v0.22.0`（`6e5c2ca0` 单次无调整 **`9m30s`** / `570.13s`，后续修复 `22e718f2` 已清零 `HTMLCollection-as-prototype.html` [`dom/collections/` `12/12 = 100%`]，Rust 1.101.0 + V8 15.8 + BoringSSL）实测 **`9,671 / 10,229` 用例通过（`94.54%`）**、**`1,465,716 / 1,471,935` 子断言通过（`99.58%`）**（较 `v0.21.0` **`+1` 题**、较 `v0.20.0` **`+70` 题**、较 `v0.19.0` **`+277` 题**、较 `v0.18.4` **`+722` 题**、较 `v0.18.1` **`+1,208` 题**、较基线 **`+5,209` 题**；不含 `encoding` 的其余 46 套件达 **`93.84%`** `8,367 / 8,916`、子断言 **`314,078 / 320,097 = 98.12%`**）——其中 **10 个套件全量直跑 100% 满分**（`WebCryptoAPI` 338/338 基于 BoringSSL · 70,992/70,992 子断言、`url` 79/79、`user-timing` 59/59、`compression` 38/38、`html/webappapis/timers` 29/29、`cors` 25/25、`urlpattern` 11/11、`fetch/data-urls` 5/5、`structured-clone` 3/3、`atob` 2/2）、**36 个套件 ≥ 90%**（`workers` 99.6%、`webmessaging` 99.4%、`streams` 99.4%、`encoding` 99.3%、`css/cssom` 99.3%、`xhr` 98.9%、`webmcp` 98.8%、`trusted-types` 98.8%、`IndexedDB` 98.7%、`webstorage` 98.2%、`eventsource` 98.1%、`content-security-policy` 97.7%、`css/selectors` 97.7%、`websockets` 97.5%、`resize-observer` 97.3%、`FileAPI` 97.3%、`fetch/api` 96.7%、`domxpath` 96.6%、`css/cssom-view` 95.4%、`resource-timing` 94.1% [+1]、`css/css-properties-values-api` 93.5%、`intersection-observer` 93.4%、`selection` 91.1%、`cookies` 90.8%、`css/css-variables` 90.8%、`hr-time` 90.5%）、**43 个套件 ≥ 80%**（`dom` 89.1%、`subresource-integrity` 87.8%、`html/semantics/interactive-elements` 87.5%、`html/semantics/tabular-data` 87.5%、`html/semantics/scripting-1` 87.4%、`html/semantics/forms` 84.2%、`performance-timeline` 81.2%；另有 `domparsing` 76.8% 与 `html/dom` 68.7%）。

  ![Diting 信息引擎在官方上游 WPT Tier-A 47 套件（@ 632168c802，10,229 条可执行用例，非完整上游 WPT）上的实测演进：从 43.97%（4,462/10,147）跃升至 v0.22.0 的 94.54%（9,671/10,229，较基线 +5,209 / 较 v0.20.0 +70），子断言突破 99.58%（1,465,716/1,471,935），全量直跑 9m30s，10 套件双 100% 满分（含 BoringSSL 版 WebCryptoAPI 338/338）、36 套件 >= 90%、43 套件 >= 80%；非 encoding 46 套件达 93.84%；同期 W3C BiDi 97.6% 位列全球第一。仅展示 Diting 自身演进，不构成竞品排名。](web/charts/fig4-wpt-tier-a-evolution.png)

  ![Diting v0.22.0 四线天花板跃升实测：W3C WebDriver BiDi 从 93.0% 跃升至 97.6%（超越 Chrome 159 96.0% 与 Firefox 162 95.6% 登顶全球第一）、WebMainBench 545 页自测从 75.28 跃升至 81.82（领先 Moli 55.53 与 Chromium 156 49.86）、Speedometer 3.1 从 2.49 升至 3.05 且峰值 RSS 压至 723.7 MB（不足无头 Chrome 1,548.3 MB 一半）、全栈切 BoringSSL 退役 19 个 RustCrypto 依赖（Cargo.lock 由 458 降至 413 包，WebCryptoAPI 338/338 满分）。](web/charts/fig14-wpt-v0220-gains-zh.png)

  ![Diting v0.22.0（22e718f2 · Rust 1.101.0 · V8 15.8 · BoringSSL）官方上游 WPT 全量 47 套件完整成绩单（8 大 Web 平台能力域全景展示）：9,671 / 10,229（94.54%）、子断言 99.58%、10 套件双 100% 满分、36 套件 >= 90%、43 套件 >= 80%、全量 9m30s。](web/charts/fig13-wpt-47-suites-scorecard-zh.png)
- **官方上游 `web-platform-tests` 18 套件核心基线（`@ 645ac95d20`，`--upstream-wpt`）**：18 个核心套件实测 **867 / 870 用例通过（99.66%）**、**65,660 / 65,664 子断言通过（99.99%）**——**100% 追平真实 Chrome 157 在该上游版本上的 867 题理论上限**——其中 **17 / 18 个核心套件用例与子断言双 100% 满分**（`WebCryptoAPI` 183/183 · 53,727/53,727 子断言、`html/semantics/forms` 118/118 · 1,385/1,385、`dom` 80/80 · 6,994/6,994、`webmcp` 69/69 · 152/152、`fetch/api` 58/58 · 1,051/1,051、`FileAPI` 49/49 · 806/806、`url` 34/34 · 440/440、`xhr` 28/28 · 99/99、`html/webappapis/timers` 20/20 · 26/26、`webstorage` 18/18 · 130/130、`webmessaging` 12/12 · 30/30、`hr-time` 11/11 · 36/36、`html/semantics/scripting-1` 6/6、`css/css-properties-values-api` 4/4 · 45/45、`intersection-observer` 3/3 · 15/15、`content-security-policy` 1/1、`resource-timing` 1/1；`workers` 172/175 · 716/720，仅余 3 项在真实 Chrome 157 上同样失败）。
- **多 Isolate 可抢占 Web Worker 引擎（`v0.15.0`）**：每次 `new Worker(...)` 按需惰性拉起独立 OS 线程 + 独立 V8 快照恢复 `v8::Isolate`（无 Worker 页面零额外线程与 Isolate 开销：`/health` 冷启动内核 RSS **23.38 MB**、`phys_footprint` **26.18 MB**），支持真正的 `<= 5 ms` 抢占式 `Worker.prototype.terminate()` 与事件队列原子丢弃（攻克 `Worker_terminate_event_queue.htm`）、跨线程 `MessageChannel` / `BroadcastChannel` / `ArrayBuffer` 零拷贝转移，以及多 Isolate CDP `Tracing` CPU Profiler 与 `Runtime.terminateExecution`。
- **`moli-wpt-compat` 兼容夹具集（1,311 项：`upstream` 866 + `ported` 445）**：60s 档通过 **1,281 / 1,311（97.71%，子断言 139,123 / 139,200 · 99.94%）**，**34 个核心子套件 100% 满分**，相比 `v0.14.0` 零回归。

  ![Diting 在 moli-wpt-compat 1,311 项夹具集（不是完整上游 WPT）上的自身通过率演进，从 Wave 7C 到 Wave 7G / v0.13.0：默认 15s 档从 68.57% 到 97.48%，60s 档 97.64%。仅 Diting 自身成绩，该夹具集上没有可比的竞品成绩。](web/charts/fig2-wpt-compat-evolution.png)
- **原生 WebMCP（默认开启）**：完整实现命令式 API（`document.modelContext`）、零 JS 侵入的声明式 HTML 表单工具自动发现（`<form toolname=...>`、`SubmitEvent.agentInvoked` / `respondWith()`、`:tool-form-active` / `:tool-submit-active`）及 CDP `WebMCP` 协议域（`enable` / `disable` / `invokeTool` / `cancelInvocation` 及生命周期事件）——默认 15s 档 **69 / 71（97.18%）**，60s 档 **71 / 71（100%）**（实战示例见 [`examples/webmcp-demo/`](examples/webmcp-demo/)）。
- **CDP 深度语义冒烟（`final12_cdp_smoke_65`）**：可运行引擎能力组 **62 / 62（100.0%）** 全过（总 65 组中仅剔除 3 组有意保留的安全/策略差异，含完整收口的 `scrollbar-visibility`），0 panic；6 大核心组 **269 / 269（100%）**。
- **第三方独立评测 WebStone 官方实测（维护者基于 `v0.18.2` 复测发布）**：
  - **WebMainBench（545 页冻存 HTML，[`webstone-site#56`](https://github.com/lexmount/webstone-site/pull/56#issuecomment-7979093738)）**：**6 款浏览器排名第 1**，综合 **67.53**（正文 `60.33`、代码 `91.13`、公式 `86.70`、表格内容 `55.79`、表格结构 `43.70`），中位耗时 **103 ms**——大幅领先 Moli 1.1.31（`55.53`、`450 ms` p50）、Chromium 156（`49.86`、`1,463 ms` p50）、Lightpanda 1.0.6（`47.27`、`378 ms` p50）、Kitesurf Beta（`46.19`、`580 ms` p50）与 Obscura 0.2.8（`39.04`、`452 ms` p50）。（注：另已合入上游 `opendatalab/WebMainBench#78`。）
  - **LexBench Web Fetch（532 题在线，[官方榜单](https://webstone.lexmount.io/?track=webfetch) · [`webstone#515`](https://github.com/lexmount/webstone/pull/515)）**：**全部 6 个本地配置排名第 1**，Full content **69.2%**、Main content **83.3%**（测于 `v0.18.2`，尚未计入 `v0.18.5`/`v0.19.0` 的大幅优化）。
- **空载功耗**：0–1 个空闲会话 **CPU 0.00%**，5 个空闲会话 **0.25%**（消除空闲标签页周期性 V8 GC 轮询）。

## 它能做什么

- **完整 Web 栈，不依赖 Chromium**——V8 + 自有 Rust HTTP/CSS/布局/绘制栈装进一个二进制。截图与渲染内置，无需下载任何东西、无需沙箱
- **真实 TLS 指纹**——生产级伪装，通过边缘检查；无指纹引擎吃 403 的地方我们过得去。CAPTCHA 与挑战页被检测、等待并如实上报，不会把挑战页当内容交出去
- **有状态会话**——登录态可注入、可导出、跨重启存活。同一个会话 id 回来时还是登录的
- **分层渲染与省 Token 提取**——静态页 ~100 ms 直出，只有页面真需要 JS 时才起 V8。`/fetch` 支持编号引用省 Token 模式（`format: "citations"` / `reference_links: true` 将内联链接折叠为 `[标题][1]`）、按标题层级 RAG `chunks` 分块、HTML 表格直出 JSON（`tables: true`）与 `exclude_selectors` 精准剔除
- **Firecrawl v1/v2 原生兼容层**——本地单二进制内置 `/v1/scrape`、`/v1/search`、`/v1/map`（及 `/v2/*` 别名），直连自有 V8、21 引擎元搜索与站点地图发现：现有 Firecrawl SDK 客户端仅改 `BASE_URL` 即可无缝切到本地零 Chromium 运行
- **聚合搜索**——7 类 21 个原生引擎（含中文互联网），并发查询、合并去重；命中带章节级摘要
- **Flow**——agent 摸出来的多步操作沉淀为可重放的 JSON 文档：重跑零模型 token
- **文档与视频产出**——markdown → 确定性 HTML + 图表（同输入同字节）；页面集导出 PDF / PPTX / DOCX 与确定性时间轴 MP4 视频
- **Generative UI 运行时**——零 Chromium 原生渲染并运行不可信的 Agent 生成 HTML/CSS/JS（微应用、看板、表单、Canvas/Grid 小游戏）：离线沙箱、规范化 `app_root` 路径隔离、50 ms JS 死循环强杀、48 MB 堆上限、脏矩形光栅化与 0% 空载 CPU
- **进程外插件扩展**——可选本地插件（`~/.diting/plugins/<id>/plugin.json`，详见 [`PLUGIN_PROTOCOL.md`](PLUGIN_PROTOCOL.md) 与极简示例 [`examples/plugins/corp-kb/`](examples/plugins/corp-kb/)）通过本地回环 HTTP 挂载自定义路由或增量私域搜索源 `search_providers`（`GET /plugins` 输出 `status`、`restart_count`、`last_exit_code`、`last_error`；`DITING_NO_PLUGINS=1` 一键关闭），核心单二进制保持 100% 自包含
- **回执文化**——每次 fetch 报告服务层级、重定向链、内容哈希。agent 依据"实际发生了什么"行动
- **本地记忆**——fetch/搜索缓存（SQLite FTS5），中文子串匹配，读过的不重付网络费

## Generative UI：面向 Agent 生成 HTML 的交互运行时

AI Agent 正越来越多地直接输出可交互的 HTML/CSS/JS（仪表盘、微应用、表单以及可玩的 Canvas/Grid 小游戏），而非静态 Markdown。Diting 在同一个单文件 Rust 二进制（冷启动仅 `~11 MB` RSS，零 Chromium）内原生渲染并运行不可信的 Agent 生成 HTML——可点击、可滚动、可键盘操控，并处于严格沙箱隔离之下。

| 实测指标（`main` 分支 release 二进制） | 实测结果 | 底层机制 |
| --- | ---: | --- |
| **冷启动首帧**（`1080×2252` XRGB8888 SHM 交互应用） | **65 ms** | 独立 `BrowserContext` + 自有 V8 + CSS/布局/绘制引擎 |
| **局部点击重绘**（占屏面积 `0.53%`） | **2 ms** | 脏矩形（dirty-rect）与滚动平移（scroll-shift）CPU 光栅化 |
| **V8 死循环强杀**（`50 ms` 交互 Watchdog） | **52 ms** | 分级加载/交互 Watchdog（对比 `10s+` 兜底，`:8089` 服务持续健康） |
| **静态页面空载 CPU** | **0%** | 响应式 `tokio::select!` 事件循环（无定时器/动画时零空转） |
| **内存与沙箱隔离** | **48 MB 上限** | 单表面严格 V8 堆上限 + 离线网络沙箱 + 规范化 `app_root` 路径隔离 |
| **运行时体量** | **~11 MB RSS** | 单文件 Rust 二进制，零 Chromium |

同一运行时提供三个通用协议入口：

1. **无头自检门禁（`diting ui-check`）**——在将生成结果呈现给用户前，以结构化 JSON 自动校验零 JS 报错、非白屏渲染帧与点击后的 DOM 变更：

```bash
diting ui-check examples/agent-ui/2048.html --width 420 --height 720 --tap 210,360 --out preview.png
```

2. **即时交互预览（`diting preview` 与 `POST /ui/session` → `/ui`）**——在任意浏览器中直接交互或试玩 Agent 生成的 HTML 与小游戏（支持鼠标、触控、滚轮、键盘及 WebSocket 实时脏矩形 PNG 流），可立即试玩 [`examples/agent-ui/snake.html`](examples/agent-ui/snake.html) 与 [`examples/agent-ui/2048.html`](examples/agent-ui/2048.html)：

```bash
# 一行命令启动本地实时交互预览
diting preview examples/agent-ui/snake.html

# 或通过运行中的 :8089 守护进程创建会话 → 浏览器打开 http://127.0.0.1:8089/ui
curl -sS -X POST http://127.0.0.1:8089/ui/session \
  -H 'Content-Type: application/json' \
  -d '{"entry":"examples/agent-ui/2048.html","width":420,"height":720}'
```

3. **原生/嵌入式 UI 合成器（`diting --ui-compositor`）**——面向手机、桌面、终端或嵌入式宿主的零拷贝 UDS NDJSON + XRGB8888 POSIX 共享内存帧缓冲，内置输入法焦点生命周期（`ime_focus` / `ime_blur` / `text_input`）以及防篡改通用双向桥 `window.__ditingHost` + `preload_js` + `:root` CSS 主题变量同步：

```bash
diting --ui-compositor /tmp/diting-ui.sock
# 通过 UDS 发送 open / touch / text_input / theme_update / host_reply 等 NDJSON 指令；
# 从 POSIX SHM 读取 XRGB8888 脏矩形帧，并接收 frame_ready / ime_focus / ime_blur / host_call 事件
```

## 快速开始

```bash
# 一行安装器：macOS（Apple Silicon）、Linux（x86_64 / arm64）、Windows（git-bash）
curl -fsSL https://raw.githubusercontent.com/yinnho/diting/main/install.sh -o install.sh
less install.sh && sh install.sh

# 或源码构建（全特性）
cargo build --release --features stealth,screenshot

diting &  # 监听 :8089
curl :8089/health          # → {"status":"ok","engine":"diting","rss_bytes":...}
curl -X POST :8089/fetch -d '{"url":"https://example.com"}' | jq -r .content
curl -X POST :8089/search -d '{"q":"rust 浏览器引擎"}' | jq '.results[:3]'
curl -X POST :8089/session/create -d '{"url":"https://example.com"}'  # → session_id
curl -X POST :8089/flow/run -d '{"steps":[{"op":"goto","url":"https://example.com"},{"op":"extract"}]}'  # 0 模型 Token 确定性重放
diting mcp  # 内置 MCP JSON-RPC 2.0 stdio 服务（16 工具：抓取、下载、搜索、站点地图、有状态会话、原生 WebMCP、Flow，零 Node.js）
node examples/webmcp-demo/mcp_server.mjs  # 可选：将页面动态 WebMCP 工具桥接为标准 MCP stdio 服务
```

### MCP 客户端一条命令自动接入（Claude Code / Cursor / OpenCode / Codex / Windsurf / VS Code / Claude Desktop）

无需 Node.js 封装或额外常驻 HTTP 守护进程，一条命令自动合并配置（保留你现有的其他 MCP 服务与设置，支持 `--dry-run` / `--print` / `--local`）：

```bash
diting setup --list         # 查看各客户端配置文件探测状态
diting setup claude-code    # 写入 ~/.claude.json（加 --local 写 ./.mcp.json）
diting setup cursor         # 写入 ~/.cursor/mcp.json
diting setup opencode       # 写入 ~/.config/opencode/opencode.json（加 --local 写 ./opencode.json）
diting setup codex          # 更新 ~/.codex/config.toml
diting setup windsurf       # 写入 ~/.codeium/windsurf/mcp_config.json
diting setup vscode         # 写入 ./.vscode/mcp.json
diting setup claude-desktop # 写入系统 Claude Desktop 配置
```

也可以手动配置：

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

**[OpenCode](https://opencode.ai)** 配置（`opencode.json` / `opencode.jsonc`）：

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

内置 16 个工具（`tools/list`）：`diting_fetch`、`diting_download`、`diting_search`、`diting_map`、`diting_session_create`、`diting_session_navigate`、`diting_session_snapshot`、`diting_session_click`、`diting_session_input`、`diting_session_eval`、`diting_session_verdict`、`diting_session_close`、`diting_webmcp_list`、`diting_webmcp_call`、`diting_flow_run`、`diting_health`。

### 零费用本地平替 Firecrawl v1/v2（Dify / LangChain / CrewAI / Open-WebUI）

本地拉起 `diting`，把现有 Firecrawl SDK 或工作流节点的 Base URL 指向 `http://127.0.0.1:8089` 即可，`/v1/scrape`、`/v1/search`、`/v1/map`（及 `/v2/*`）直接由内置 V8 和 21 引擎元搜索接管：

```bash
DITING_BIND=127.0.0.1:8089 diting &

# Dify / Open-WebUI / LangChain / CrewAI 环境变量：
export FIRECRAWL_API_URL=http://127.0.0.1:8089
export FIRECRAWL_API_KEY=local

# 直接 HTTP 调用或 Firecrawl Python SDK（FirecrawlApp(api_key="local", api_url="http://127.0.0.1:8089")）：
curl -sS -X POST http://127.0.0.1:8089/v1/scrape -d '{"url":"https://example.com","formats":["markdown"]}'
curl -sS -X POST http://127.0.0.1:8089/v1/search -d '{"query":"rust 浏览器引擎","limit":5}'
```

[![yinnho/diting MCP server](https://glama.ai/mcp/servers/yinnho/diting/badges/score.svg)](https://glama.ai/mcp/servers/yinnho/diting)

Playwright 走同一端口的 CDP（`v0.19.0` 实测 WebStone Headless L2 `181/181`、L1 `raw_cdp` `374/375`、Playwright L1+L2 `133/133`）。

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

这条路径再加上 `locator.click()`、`locator.fill()` 和 `page.setContent()`。屏幕外的目标会滚进视口。可以同时接多个 CDP 客户端。一个连接断开时，只关掉它自己打开的页面。

同一 `:8089` 端口同时原生提供 **W3C WebDriver Classic 与 BiDi**（**97.6% / `5,539 / 5,674` 全 9 域通过——超越 Chrome 159 `96.0%` 与 Firefox 162 `95.6%` 跃居全球第一**）——既支持直连 `ws://127.0.0.1:8089/session` 独立 BiDi 会话，也支持通过 Classic `POST /session`（`{"capabilities":{"alwaysMatch":{"webSocketUrl":true}}}`）升级握手，覆盖 `errors`、`session`、`browser`、`browsingContext`、`script`、`log`、`network`、`storage`、`input` 全部 9 大域。

## 它的位置

Computer-use agent 有两层：GUI 层驱动整个桌面；**引擎层**让页面本身成为机器。Diting 是引擎层——DOM 动作进、结构化状态出，每会话一个进程而不是一台虚拟机。它是实时检索仪器，不是爬虫：没有跟随链接的递归、支持可选每域名/每会话限频（`DITING_DOMAIN_RATE_PER_MIN` / `DITING_SESSION_PAGE_LIMIT`）、robots.txt 默认不拦（运营者可开）。

Apache-2.0 自托管——单个本地二进制，零外部运行时依赖。

## 文档

- [Agent 指南与路由速查](SKILL.md) · [插件协议 v1](PLUGIN_PROTOCOL.md) · [LLM agent 安装指引](llms-install.md)
- [AI Agent 四维端到端基准](bench/agent-e2e/README.md) · [原生 WebMCP 实战 Demo](examples/webmcp-demo/README.md) · [增量私域搜索插件示例](examples/plugins/corp-kb/README.md)
- 兼容 Firecrawl 客户端（`/v1/scrape`），任何 HTTP 客户端即接即用——无需 SDK

## Star History

[![Star History Chart](https://api.star-history.com/svg?repos=yinnho/diting&type=Date)](https://star-history.com/#yinnho/diting&Date)

## 致谢

diting 的 JavaScript 运行时层建立在 [Obscura](https://github.com/h4ckf0r0day/obscura)（Apache-2.0）的工作之上。
许多兼容性修复跟随 Obscura 的改动，并在源码注释中以 `upstream <commit>` 标注来源。详见 [`NOTICE`](NOTICE)。

## 许可

Apache-2.0，详见 [`LICENSE`](LICENSE) 与 [`NOTICE`](NOTICE)。
