# llms-install.md — Installing Diting

Diting is a local, self-hosted Rust + V8 web & information engine for AI agents: one binary exposing HTTP REST, drop-in Firecrawl v1/v2 (`/v1/scrape`, `/v1/search`, `/v1/map`, `/v2/*`), Playwright CDP, native WebMCP (enabled by default), and a built-in 16-tool MCP JSON-RPC 2.0 stdio server (`diting mcp`). Zero Chromium, zero Docker, zero Node.js.

## Option A — Homebrew (macOS & Linux — recommended)

```bash
brew install yinnho/tap/diting
```

## Option B — Universal 5-platform installer (macOS arm64 / Linux gnu & static musl / Windows git-bash)

The installer detects your platform, verifies the SHA-256 digest, installs `diting` on `PATH`, and runs `diting doctor`:

```bash
curl -fsSL https://diting.aginx.net/install.sh -o install.sh
less install.sh && sh install.sh
```

Or download `diting-<version>-<target>.tar.gz` (or `.zip` on Windows) from https://github.com/yinnho/diting/releases/latest
(`aarch64-apple-darwin`, `x86_64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `x86_64-pc-windows-msvc`).

## Start as local HTTP / CDP / Firecrawl server

```bash
DITING_BIND=127.0.0.1:8089 diting &
curl -sS http://127.0.0.1:8089/health   # → {"status":"ok","engine":"diting","version":"0.18.5",...}
```

## Or connect directly as an MCP stdio server (16 tools, zero Node.js)

One-command client configuration (supports `claude-code`, `claude-desktop`, `cursor`, `opencode`, `windsurf`, `vscode`, `codex`):

```bash
diting setup claude-code   # or: diting setup --list / --dry-run
```

Or add manually:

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

## First calls

```bash
# Token-saving citation Markdown + heading-aware RAG chunks + JSON tables
curl -sS -X POST http://127.0.0.1:8089/fetch \
  -H 'Content-Type: application/json' \
  -d '{"url":"https://example.com","format":"citations","chunks":true,"tables":true}'

# Drop-in Firecrawl v1/v2 site map & search
curl -sS -X POST http://127.0.0.1:8089/v1/map \
  -H 'Content-Type: application/json' \
  -d '{"url":"https://diting.aginx.net","limit":20}'

# 21-engine concurrent meta-search
curl -sS -X POST http://127.0.0.1:8089/search \
  -H 'Content-Type: application/json' \
  -d '{"q":"rust browser engine","max_results":5}'

# Interactive session
curl -sS -X POST http://127.0.0.1:8089/session/create \
  -H 'Content-Type: application/json' \
  -d '{"url":"https://example.com"}'
```

## Surfaces

`fetch` (markdown / citations / RAG chunks / tables / `exclude_selectors` / `disable_css` / `wait_ms`), `search` (21 native engines), Firecrawl v1/v2 (`/v1/scrape`, `/v1/search`, `/v1/map`, `/v2/*`), `download` (`diting_download`), `screenshot`, `eval`, `click`, `flow/run`, stateful sessions (`create`/`snapshot`/`click`/`input`/`scroll`/`eval`/`screenshot`/`export`/`close`), Playwright CDP on `:8089`, native WebMCP, and built-in 16-tool `diting mcp`. Full route guide: [SKILL.md](SKILL.md); inspect a running instance at `GET /doctor`.
