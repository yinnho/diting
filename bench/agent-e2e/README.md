# Diting AI Agent End-to-End 4-Metric Benchmark (`bench/agent-e2e/`)

A zero-dependency (Node.js 22+) reproducible end-to-end agent benchmark measuring the **four operational metrics** that determine real-world AI agent cost and reliability:

1. **Task Completion Rate (`%`)** — strict programmatic verification across 10 multi-step Online-Mind2Web-modeled agent tasks (`core`) and 10 live public sites (`live`).
2. **End-to-End Latency (`p50` / `p95` / `total ms`)** — wall-clock execution time across static reads, JS SPAs, cookie-authenticated sessions, multi-control forms, async XHR outcomes, nested iframes, WebMCP tools, and workflow replay.
3. **Resident Memory (`Cold RSS` / `Peak RSS` in MB)** — kernel-reported process RSS via `GET /health` (`rss_bytes`, `MACH_TASK_BASIC_INFO` on macOS / `/proc/self/statm` on Linux) combined with `ps` whole-process-tree RSS (capturing all child helper processes when benchmarking against Headless Chrome).
4. **Model Context Token Consumption (`tokens`)** — deterministic context accounting (`ceil(utf8_bytes / 4)` for text observations/schemas/outputs + `765 tokens` per viewport screenshot in screenshot-driven loops + `0 tokens` for server-side `POST /flow/run` replay).

## Reference Results (`--suite core`, Apple Silicon `--release`)

| Hard Metric | Diting Native (Information Engine) | CDP Screenshot + Full-DOM Loop | Advantage |
| --- | ---: | ---: | ---: |
| **1. Task Completion Rate** | **10 / 10 (100.0%)** | 10 / 10 (100.0%) | Parity / Zero Hard Failures |
| **2. E2E Latency (p50 / Total)** | **88.9 ms** (850.3 ms) | 186.8 ms (1,661.7 ms) | **1.95× faster** engine time |
| **3. Resident Memory (Cold / Peak RSS)** | **43.5 MB / 101.9 MB** | 43.5 MB / 114.6 MB (Chrome: ~2 GB/tab) | Single-binary footprint |
| **4. LLM Context Tokens (10 Tasks)** | **1,517 tok** | 18,907 tok | **-92.0% (12.5× leaner)** |

## Quick Run

```bash
# 1. Deterministic 10-task offline suite (100% reproducible on any machine or CI)
node bench/agent-e2e/run_agent_bench.mjs --suite core --diting ./target/release/diting

# 2. Direct head-to-head against local Headless Chrome (auto-discovered if installed)
node bench/agent-e2e/run_agent_bench.mjs --suite core \
  --diting ./target/release/diting \
  --chrome-bin "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"

# 3. Include live public web retrieval & form tasks + export JSON report
node bench/agent-e2e/run_agent_bench.mjs --suite all \
  --diting ./target/release/diting \
  --json-out bench/results/agent-e2e-latest.json
```

## Task Matrix (`--suite core`)

| ID | Scenario | Diting Native Primitive Tested |
| --- | --- | --- |
| `T01_static_doc_extract` | Technical documentation quota lookup | Tiered `/fetch` + `selector` markdown fast path |
| `T02_spa_hydrated_state` | Hydrated release telemetry SPA | `/fetch` + `js_extract` structured state read |
| `T03_catalog_filter_pagination` | Multi-condition compute catalog filter + page 2 | `/session/*` compact `snapshot` + `select`/`input`/`click` |
| `T04_auth_login_cookie_persist` | Form login (`302` + `HttpOnly` cookie) → billing invoice | Stateful session cookie jar across redirects |
| `T05_flight_booking_form` | Multi-control corporate flight itinerary form | `/session/*` form controls + validation confirmation |
| `T06_xhr_ticket_net_watch` | Async SPA `fetch()` POST escalation ticket | `POST /session/:id/net-watch` (`body_contains` receipt) |
| `T07_iframe_subdoc_extract` | Embedded `<iframe>` customs tariff widget | Same-origin subdocument DOM traversal |
| `T08_ledger_80row_aggregation` | 80-row accounts-payable ledger aggregation | In-engine `js_extract` vs full-table LLM context dump |
| `T09_webmcp_typed_procurement` | Dual declarative `<form toolname>` + imperative `modelContext` | CDP `WebMCP.enable` + `WebMCP.invokeTool` |
| `T10_flow_zero_token_replay` | Distilled 5-step escalation workflow replay | `POST /flow/run` (**0 LLM tokens**) + auto-armed `net_watch` |
