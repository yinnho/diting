# Diting Native WebMCP Live Demo & Token/Latency Benchmark

Diting implements **WebMCP** natively and enables it by default (`71 / 71` conformance at 60s cap):

1. **Declarative HTML Form Tools (`<form toolname="..." tooldescription="..." toolautosubmit>`)**: zero JavaScript SDK needed to expose typed JSON Schema from standard HTML `<input>`, `<select>`, and checkbox controls (auto-discovered by CDP `WebMCP.enable` even when the page never accesses `document.modelContext`), with `SubmitEvent.agentInvoked` / `respondWith()` and `:tool-form-active` CSS state.
2. **Imperative JavaScript Tools (`document.modelContext.registerTool(...)`)**: dynamic in-page tool registration with JSON Schema, safety annotations (`readOnlyHint`, `consequentialHint`), and `AbortSignal` cancellation.
3. **CDP `WebMCP` Domain (`WebMCP.enable`, `WebMCP.invokeTool`, `WebMCP.cancelInvocation`)**: zero-overhead protocol discovery and execution without brittle CSS selectors or repeated screenshots.

All scripts in this folder require **only Node.js 22+** (zero `npm install`).

## 1. Run the One-Command A/B Benchmark

Compares completing the exact same two-stage enterprise procurement task (*search in-stock H200 GPUs → submit a 4-unit priority purchase order*) via **Traditional Screenshot + DOM Snapshot + Selector Clicks** vs. **Native Diting WebMCP**, and smoke-tests the standard MCP JSON-RPC 2.0 stdio bridge:

```bash
node examples/webmcp-demo/benchmark_vs_dom.mjs --rounds 5 --diting ./target/release/diting
```

### Measured `--release` Results (`--rounds 5`, Apple Silicon macOS)

| Metric | Traditional (Screenshot + DOM + Selectors) | Native Diting WebMCP | Advantage |
| --- | ---: | ---: | --- |
| Action Round-Trips | `14` | **`3`** | **`4.7× fewer`** |
| Screenshots Decoded | `3` | **`0`** | **`0 vision tiles`** |
| Engine E2E Latency (`p50`) | `309.4 ms` | **`208.8 ms`** | **`1.48× faster`** (before 3–14 turns of LLM vision inference) |
| Raw Observation Payload | `274.3 KB` | **`1.8 KB`** | **`149.5× smaller`** |
| Est. LLM Context Tokens | `3,551 tok` | **`470 tok`** | **`-86.8%` (`7.6× leaner`)** |
| MCP Stdio Bridge Smoke (`mcp_server.mjs`) | — | **`PASS`** | Exposed `webmcp_navigate`, `search_inventory`, `create_purchase_order` |

## 2. Attach Any MCP Client (Claude Desktop / Cursor / Gemini CLI)

Start Diting locally (add `DITING_ALLOW_PRIVATE_NETWORK=1` only if opening localhost demo pages):

```bash
diting &
```

Add `examples/webmcp-demo/mcp_server.mjs` to your MCP client configuration:

```json
{
  "mcpServers": {
    "diting-webmcp": {
      "command": "node",
      "args": ["/absolute/path/to/diting/examples/webmcp-demo/mcp_server.mjs"],
      "env": {
        "DITING_URL": "http://127.0.0.1:8089"
      }
    }
  }
}
```

Once connected, call `webmcp_navigate` with any WebMCP-enabled URL; the bridge automatically pushes `notifications/tools/list_changed` so your agent can invoke the page's live tools directly.
