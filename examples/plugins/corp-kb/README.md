# Example Plugin: `corp-kb` (Additive Private Search Provider)

A zero-dependency [Plugin Protocol v1](../../../PLUGIN_PROTOCOL.md) example written in ~120 lines of standard Node.js (`node:http`, no `npm install` required).

It demonstrates how teams attach private intranet or enterprise data sources to Diting **without forking the engine or touching the 21 built-in public search engines**:

- **Additive `search_providers` (`["corp_kb"]`)**: automatically appears in `GET /engines` and can be queried via `POST /search` (either standalone with `{"q": "...", "engines": ["corp_kb"]}` or blended alongside built-in public engines like `bing` / `github` / `arxiv` with URL deduplication).
- **On-demand lifecycle (`"activation": "on_demand"`)**: consumes **0 MB RAM** until a request hits `corp_kb` or `/ext/kb/stats`, then reaps cleanly after `idle_timeout_secs`.
- **Agent-discoverable docs (`GET /plugins/corp-kb/docs`)**: exposes this Markdown file so connected agents can inspect custom endpoints and search provider capabilities at runtime.

## Quick Run (No Global Install Needed)

Point `DITING_PLUGINS_DIR` at `examples/plugins` and start `diting`:

```bash
DITING_PLUGINS_DIR=./examples/plugins diting &
BASE=http://127.0.0.1:8089

# 1. Inspect loaded plugin metadata & status (initially "idle", 0 MB child RSS)
curl -sS $BASE/plugins | jq .

# 2. Query the private knowledge base through Diting's standard /search API
curl -sS -X POST $BASE/search \
  -H "Content-Type: application/json" \
  -d '{"q":"single-binary plugin token","engines":["corp_kb"]}' | jq .

# 3. Hit the custom extension route (status transitions to "running")
curl -sS $BASE/ext/kb/stats | jq .

# 4. Read plugin documentation via Diting's introspection endpoint
curl -sS $BASE/plugins/corp-kb/docs
```

## Installing Permanently

Copy the directory into `~/.diting/plugins/corp-kb`:

```bash
mkdir -p ~/.diting/plugins
cp -R examples/plugins/corp-kb ~/.diting/plugins/corp-kb
```
