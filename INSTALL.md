# diting — agent 自装指南（本文件写给 AI agent 读）

用户会把这句话丢给你：「帮我安装 diting：
https://raw.githubusercontent.com/yinnho/diting/main/INSTALL.md」。
照下面做，全程不需要用户敲命令。

## 0. 先查是否已装

```bash
curl -s http://127.0.0.1:8089/health
```

`{"status":"ok","engine":"diting",...}` = 已在跑，跳到第 2 步。

## 1. 安装（四选一，按序尝试）

```bash
# Homebrew（macOS / Linux 首选）
brew install yinnho/tap/diting

# 或一行安装器（macOS / Linux gnu & 静态 musl / Windows 五平台通用）：自动识别平台、下载、校验 sha256、放进 PATH、跑自检
curl -fsSL https://diting.aginx.net/install.sh -o install.sh && sh install.sh

# 或预编译二进制：去 https://github.com/yinnho/diting/releases/latest
# 选对应平台（macOS Apple Silicon arm64、Linux x64/arm64-musl、Windows x64），下载 -> 校验 sha256 -> 放进 PATH

# 或源码（基于最新 Rust 1.101.0+ · Edition 2024，仓库根目录 `rust-toolchain.toml` 自动锁定）
git clone https://github.com/yinnho/diting && cd diting && cargo build --release -p diting-browser --features stealth,screenshot
```

装完自检（特性/字体/出口体检）：

```bash
diting doctor
```

## 2. 启动并验证

```bash
diting            # 监听 127.0.0.1:8089，前台进程，别后台丢着不管（对外绑定 0.0.0.0 需设 DITING_BIND 与 DITING_TOKEN）
curl -s http://127.0.0.1:8089/health        # 期待 status:"ok"
curl -s -X POST http://127.0.0.1:8089/fetch -H 'content-type: application/json' \
     -d '{"url":"https://example.com"}'     # 期待 markdown 正文——真验一发
```

两个都通才算装好；不通就带着报错全文回来找用户，别瞎猜。

## 3. 装完之后你会用到什么

- **读页/省 Token 提取**：`POST /fetch {"url":...}`（支持 `format: "citations"` 编号引用省 Token、`chunks: true` 按标题 RAG 分块、`tables: true` HTML 表格直出 JSON、`exclude_selectors` 剔除干扰区域）；截图 `POST /screenshot`；21 引擎并发搜索 `POST /search {"q":...}`
- **Firecrawl v1/v2 本地兼容**：`POST /v1/scrape`、`/v1/search`、`/v1/map`（及 `/v2/*` 别名），Firecrawl SDK 只改 `BASE_URL` 即可无缝切换
- **内置 16 工具 MCP stdio 服务**：`diting mcp`（零 Node.js，直接接入 Claude Code / Cursor / Codex，含 `diting_download`、`diting_map` 与 `disable_css`/`wait_ms`）
- **交互浏览与 CDP**：`POST /session/create` → `snapshot/click/input/eval`，以及同端口 Playwright `connectOverCDP` 与原生 WebMCP
- **服务端 flow**（`workflow/<name>/flow.json`，`POST /flow/run {"name":...}`）：0-Token 确定性重放
- 境外站（v2ex/youtube 等）可带 `DITING_PROXY` 环境变量启动
  （如 `DITING_PROXY=socks5h://127.0.0.1:8800 diting`）；
  国内站直连不受影响（按域名清单自动分流）

## 4. 边界

- 引擎不管业务逻辑：flow 是盘上的数据资产，改 flow 不用重编
- 不自动解验证码；登录墙走 QR 接管（`/live?session=<id>` 人肉过）
