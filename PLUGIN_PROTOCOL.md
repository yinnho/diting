# Diting Plugin Protocol Specification (v1)

> **Status**: Stable Draft (`protocol_version = 1`)  
> **Scope**: Out-of-process local plugin architecture for the open-source Diting information engine (`yinnho/diting`).

Diting is a single-binary, local/self-hosted Rust information engine. To keep the public core 100% open-source, auditable, and reproducible—while allowing optional external extensions (custom enterprise search providers, domain-specific integrations, or private/commercial workflows)—Diting supports out-of-process local plugins over loopback HTTP/1.1.

---

## 1. Design Principles

1. **Pure, reproducible single-binary core**: The `yinnho/diting` repository and its release artifacts are built strictly from public source with zero closed-source build-time injection. Diting's core information-engine capabilities—**search** (20+ built-in metasearch engines), **fetch** (`/fetch`, `/v1/scrape`, stateful `/session/*` & `/flow/run`), and **export** (`/render`, `/render_markdown`, `/pdf`, `/video`)—all ship natively in the single `diting` binary and are never split out into required plugins.
2. **Zero plugins by default, additive extension only**: Plugins exist strictly for optional external extensions, custom internal search sources, or private integrations. When no plugins are installed, Diting spawns zero extra processes and incurs zero overhead. Every loaded plugin is logged at startup (ID, version, binary SHA-256 prefix, mounted routes, override flags) and exposed via `GET /plugins`.
3. **Process isolation & language agnosticism**: Each plugin runs as an independent OS child process speaking HTTP/1.1 + JSON. Plugins may be written in Rust, Go, Python, Node.js, or any other language; a plugin crash or OOM cannot crash the Diting engine.
4. **Cross-platform uniformity**: Transport is `127.0.0.1:<ephemeral_port>` across macOS, Linux, and Windows, secured by per-launch 256-bit random tokens.
5. **On-demand activation**: Infrequently used external plugins can use `"activation": "on_demand"` so they consume 0 MB RAM when idle and shut down automatically after `idle_timeout_secs`.

---

## 2. Discovery & Manifest (`plugin.json`)

### 2.1 Directory Layout & Environment Controls

| Setting | Default / Behavior | Purpose |
|---|---|---|
| Plugin root | `~/.diting/plugins/` | Override via `DITING_PLUGINS_DIR` |
| Manifest path | `<root>/<plugin-id>/plugin.json` | One directory per plugin; directory name must match `id` |
| Global disable | `DITING_NO_PLUGINS=1` | Disables all plugin loading (CI, benchmarks, strict mode) |
| Allowlist | `DITING_PLUGINS_ALLOW=a,b` | When non-empty, only listed plugin IDs are loaded |

### 2.2 Manifest Schema (`protocol_version = 1`)

```json
{
  "protocol_version": 1,
  "id": "corp-kb",
  "version": "0.1.0",
  "description": "Private intranet knowledge-base search and custom webhook exporter",
  "min_diting_version": "0.13.1",
  "command": "./diting-plugin-corp-kb",
  "args": [],
  "activation": "on_demand",
  "startup_timeout_ms": 5000,
  "idle_timeout_secs": 300,
  "routes": [
    { "path": "/ext/kb/sync", "methods": ["POST"], "match": "exact", "timeout_secs": 60 }
  ],
  "search_providers": ["corp_kb"],
  "docs": {
    "readme": "README.md"
  }
}
```

#### Field Rules

- `protocol_version`: Must be `1`.
- `id`: Matches `^[a-z0-9][a-z0-9_-]{0,63}$`, globally unique, and equal to the parent directory name.
- `command`: Executable path relative to the plugin directory (path traversal `..` is rejected) or a command resolvable on `PATH`.
- `activation`:
  - `"eager"`: Started when Diting boots (recommended for high-frequency endpoints or route overrides).
  - `"on_demand"` (default): Started on the first matching request and gracefully stopped after `idle_timeout_secs` (default `300`) of inactivity.
- `routes[]`:
  - `path`: Must start with `/`.
  - `match`: `"exact"` (default) or `"prefix"` (path-segment prefix: `"/ext"` matches `"/ext"` and `"/ext/foo"`, not `"/external"`).
  - `methods`: HTTP methods (default `["GET", "POST", "PUT", "DELETE", "PATCH"]`).
  - `override`: `bool` (default `false`). **Enforced at startup**: any route overlapping a built-in Diting endpoint (e.g., `/flow/run`, `/fetch`, `/search`, `/session/*`) is rejected unless `"override": true` is set explicitly.
  - `timeout_secs`: Per-request proxy timeout in seconds (default `30`, max `600`).
- `search_providers[]` (optional): **Additive** custom search provider identifiers merged into `GET /engines` and dispatched from `POST /search`. Built-in native Diting search engine names (`baidu`, `bing`, `sogou`, `wikipedia`, `arxiv`, etc.) are protected and cannot be claimed by plugins.
- `docs.readme` (optional): Relative path to a Markdown file inside the plugin directory, served read-only via `GET /plugins/:id/docs`.

### 2.3 Reserved Core Routes (Never Overridable)

Plugins declaring any route overlapping the following paths are rejected at load time (even with `"override": true`):

- `/`, `/status`, `/health`, `/doctor`, `/engines`
- `/plugins`, `/plugins/*`
- `/json`, `/json/*`, `/devtools/*` (CDP)
- `/wd/*` (WebDriver)
- `/_plugin/*` (internal plugin control plane)

### 2.4 Conflict Resolution

If two plugins claim overlapping `(method, path)` pairs, Diting fails fast at startup with a clear error naming both plugins and the conflicting route.

---

## 3. Process Lifecycle & Transport

### 3.1 Host-Injected Environment Variables

| Variable | Example | Description |
|---|---|---|
| `DITING_PROTOCOL_VERSION` | `1` | Protocol major version |
| `DITING_PLUGIN_ID` | `corp-kb` | Plugin ID |
| `DITING_PLUGIN_BIND` | `127.0.0.1:54321` | Loopback `host:port` the plugin must bind |
| `DITING_PLUGIN_TOKEN` | `<64 hex chars>` | Per-launch random 256-bit token; plugin verifies `X-Diting-Plugin-Token` |
| `DITING_HOST_URL` | `http://127.0.0.1:8089` | Diting host base URL for callbacks |
| `DITING_HOST_TOKEN` | `<64 hex chars>` | Per-launch random 256-bit token for `X-Diting-Host-Token` callbacks |
| `DITING_DATA_DIR` | `~/.diting/plugin-data/<id>` | Persistent per-plugin data directory (created by host) |

### 3.2 Required Plugin Control Endpoints

1. **`GET /_plugin/health`**
   - Returns `200 OK` with JSON:
     ```json
     { "ok": true, "id": "corp-kb", "version": "0.1.0", "protocol_version": 1 }
     ```
   - Host polls every 50 ms until `200 OK` or `startup_timeout_ms` expires.
2. **`POST /_plugin/shutdown`** (must verify `X-Diting-Plugin-Token`)
   - Invoked on host shutdown or `on_demand` idle timeout. Plugin returns `200 OK` and exits cleanly.
   - If the process does not exit within 3 s, host sends `SIGTERM` (terminate on Windows), followed by `SIGKILL` after 2 s.

### 3.3 Crash Isolation & Supervision

- `eager` plugins that exit unexpectedly are restarted with exponential backoff (1 s, 2 s, 4 s; max 3 restarts per 60 s window). Beyond that, the plugin is marked `degraded` and matching requests return `502 Bad Gateway`:
  ```json
  { "error": "plugin_unavailable", "plugin": "<id>", "detail": "..." }
  ```
- `on_demand` plugins are lazily restarted on the next matching request.
- Plugin `stderr` is forwarded to host logs prefixed with `[plugin:<id>]`.

---

## 4. Security, Route Override & Bypass

1. **Mutual Per-Launch Tokens**:
   - Host → Plugin: every proxied request carries `X-Diting-Plugin-Token: <DITING_PLUGIN_TOKEN>`.
   - Plugin → Host: callbacks carry `X-Diting-Host-Token: <DITING_HOST_TOKEN>`.
2. **Safe Route Override (`X-Diting-Bypass-Plugin: 1`)**:
   - When a plugin declares `{ "path": "/flow/run", "override": true }`, external `POST /flow/run` requests are routed to the plugin.
   - To delegate back to Diting's built-in handler without recursion, the plugin sends `POST $DITING_HOST_URL/flow/run` with both `X-Diting-Host-Token` and `X-Diting-Bypass-Plugin: 1`.
   - External clients cannot spoof `X-Diting-Bypass-Plugin: 1`: the header is ignored unless accompanied by a valid `X-Diting-Host-Token`.
3. **Streaming Proxy**:
   - Request and response bodies are streamed end-to-end without full buffering, preserving `Content-Type`, `Content-Disposition`, `Content-Length`, `Transfer-Encoding`, and SSE (`text/event-stream`).

---

## 5. Standard Capabilities

### 5.1 HTTP Route Extension
Transparent streaming proxy for any declared `routes[]`.

### 5.2 Search Provider Extension
Plugins declaring `search_providers` implement:
- **`POST /_plugin/search`**
  - Request: `{ "provider": "<name>", "query": "...", "limit": 10, "params": {} }`
  - Response: `{ "results": [{ "title": "...", "url": "...", "snippet": "...", "extra": {} }] }`

### 5.3 Introspection & Agent Discovery
- **`GET /plugins`**: Lists all loaded plugins (`id`, `version`, `status`, `restart_count`, `last_exit_code`, `last_error`, `activation`, `routes`, `search_providers`, `has_docs`, `binary_sha256`).
- **`GET /plugins/:id/docs`**: Returns the plugin's `docs.readme` Markdown content for AI Agent discovery.

---

## 6. Host Primitives for Plugins

In addition to all existing Diting endpoints (`/fetch`, `/open`, `/session/*`, `/flow/run`, CDP), Diting provides a generic network-observation primitive usable by any plugin or automation client:

- **`POST /session/:id/net-watch`**: Arm URL/status/body match rules on a session (matches document, subresource, and script-initiated `fetch()` / `XMLHttpRequest` exchanges, including redirected landing URLs and retained response bodies; flow documents declaring a top-level `net_watch` or `signatures` array also arm automatically before step 0 when `POST /flow/run` creates a session).
  ```json
  {
    "rules": [
      {
        "id": "publish_ok",
        "url_contains": "/api/publish",
        "status_min": 200,
        "status_max": 299,
        "body_contains": "\"ok\":true"
      }
    ]
  }
  ```
  Response: `{ "armed": 1 }`
- **`GET /session/:id/net-watch/hits?drain=false`**:
  - `drain=false` (default): Peek recorded hits without clearing.
  - `drain=true`: Return and clear recorded hits.
  - Response: `{ "hits": [{ "rule_id": "publish_ok", "url": "...", "status": 200, "ts_ms": 1797062053000 }] }`
