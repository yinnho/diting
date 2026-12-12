#!/usr/bin/env node
// Reproducible head-to-head benchmark:
//   Path A: Traditional Agent Loop (Screenshot + Accessibility/DOM Snapshot + Multi-step Element Refs)
//   Path B: Native Diting WebMCP Loop (CDP `WebMCP.enable` + 2 typed `WebMCP.invokeTool` calls)
// Also runs an end-to-end smoke check on `mcp_server.mjs` over JSON-RPC stdio.
//
// Usage:
//   node examples/webmcp-demo/benchmark_vs_dom.mjs [--rounds 5] [--diting ./target/release/diting]

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import readline from "node:readline";
import { performance } from "node:perf_hooks";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "../..");
const SHOP_HTML = fs.readFileSync(path.join(__dirname, "shop.html"), "utf8");

// Standard 800x600 viewport image vision-token cost (~765 tokens)
// Text payload token accounting: ceil(utf8_bytes / 4).
const VISION_TOKENS_800X600 = 765;
const textTokens = (str) => Math.ceil(Buffer.byteLength(String(str), "utf8") / 4);

function parseArgs() {
  const argv = process.argv.slice(2);
  let rounds = 5;
  let ditingBin = process.env.DITING_BIN || path.join(REPO_ROOT, "target/release/diting");
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--rounds" && argv[i + 1]) rounds = Number(argv[++i]);
    else if (argv[i] === "--diting" && argv[i + 1]) ditingBin = argv[++i];
  }
  return { rounds, ditingBin };
}

function median(values) {
  const sorted = [...values].sort((a, b) => a - b);
  return sorted[Math.floor(sorted.length / 2)];
}

async function startFixtureServer() {
  const server = http.createServer((req, res) => {
    res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
    res.end(SHOP_HTML);
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  const { port } = server.address();
  return { server, url: `http://127.0.0.1:${port}/shop.html` };
}

async function allocatePort() {
  const srv = http.createServer();
  await new Promise((r) => srv.listen(0, "127.0.0.1", r));
  const { port } = srv.address();
  await new Promise((r) => srv.close(r));
  return port;
}

async function startDiting(binary) {
  const port = await allocatePort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const tmpData = fs.mkdtempSync("/tmp/diting-webmcp-bench-");
  const proc = spawn(binary, [], {
    env: {
      ...process.env,
      DITING_BIND: `127.0.0.1:${port}`,
      DITING_ALLOW_PRIVATE_NETWORK: "1",
      DITING_NO_PLUGINS: "1",
      DITING_RESTORE_SESSIONS: "0",
      DITING_STORE: "0",
      DITING_CACHE_TTL_SECS: "0",
      DITING_COOKIE_STORE_DIR: tmpData,
    },
    stdio: ["ignore", "ignore", "pipe"],
  });
  for (let i = 0; i < 120; i++) {
    try {
      const r = await fetch(`${baseUrl}/health`);
      if (r.ok) return { proc, baseUrl, tmpData };
    } catch {
      // wait for startup
    }
    await new Promise((r) => setTimeout(r, 50));
  }
  proc.kill("SIGKILL");
  throw new Error(`Diting failed to start on ${baseUrl}`);
}

async function postJson(baseUrl, route, body) {
  const rawReq = JSON.stringify(body);
  const resp = await fetch(`${baseUrl}${route}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: rawReq,
  });
  const rawResp = await resp.text();
  if (!resp.ok) throw new Error(`POST ${route} HTTP ${resp.status}: ${rawResp.slice(0, 200)}`);
  return { data: JSON.parse(rawResp), rawResp };
}

async function postText(baseUrl, route) {
  const resp = await fetch(`${baseUrl}${route}`, { method: "POST" });
  const rawResp = await resp.text();
  if (!resp.ok) throw new Error(`POST ${route} HTTP ${resp.status}: ${rawResp.slice(0, 200)}`);
  return rawResp;
}

async function getJson(baseUrl, route) {
  const resp = await fetch(`${baseUrl}${route}`);
  const rawResp = await resp.text();
  if (!resp.ok) throw new Error(`GET ${route} HTTP ${resp.status}: ${rawResp.slice(0, 200)}`);
  return { data: JSON.parse(rawResp), rawResp };
}

function refById(snapJson, id) {
  const el = (snapJson.elements || []).find((e) => e.id === id);
  if (!el) throw new Error(`Snapshot missing element #${id}`);
  return el.ref;
}

// Path A: Traditional Screenshot + DOM Snapshot/State + Multi-step Element Ref Automation
async function runTraditionalDomLoop(baseUrl, pageUrl) {
  const t0 = performance.now();
  let roundTrips = 0;
  let contextTextBytes = 0;
  let pngBytes = 0;
  let screenshotsTaken = 0;

  // Turn 1: Open session + take initial screenshot, state & snapshot to locate search controls
  const created = await postJson(baseUrl, "/session/create", { url: pageUrl });
  roundTrips++;
  const sid = created.data.session_id;

  try {
    const snap1 = await getJson(baseUrl, `/session/${sid}/snapshot`);
    roundTrips++;
    contextTextBytes += Buffer.byteLength(snap1.rawResp);

    const shot1 = await postJson(baseUrl, `/session/${sid}/screenshot`, { full_page: false });
    roundTrips++;
    screenshotsTaken++;
    pngBytes += Buffer.byteLength(shot1.data.image_base64 || shot1.data.screenshot_base64 || "", "base64");

    // Turn 2: Fill keyword "H200", select category "gpu", click Filter button by snapshot refs
    await postJson(baseUrl, `/session/${sid}/input`, {
      ref: refById(snap1.data, "q-input"),
      text: "H200",
    });
    roundTrips++;
    await postJson(baseUrl, `/session/${sid}/input`, {
      ref: refById(snap1.data, "cat-select"),
      text: "gpu",
    });
    roundTrips++;
    const filterClick = await postJson(baseUrl, `/session/${sid}/click`, {
      ref: refById(snap1.data, "filter-btn"),
    });
    roundTrips++;
    contextTextBytes += Buffer.byteLength(filterClick.rawResp);

    // Observe filtered table via screenshot + snapshot to extract SKU NV-H200-SXM & order refs
    const snap2 = await getJson(baseUrl, `/session/${sid}/snapshot`);
    roundTrips++;
    contextTextBytes += Buffer.byteLength(snap2.rawResp);

    const shot2 = await postJson(baseUrl, `/session/${sid}/screenshot`, { full_page: false });
    roundTrips++;
    screenshotsTaken++;
    pngBytes += Buffer.byteLength(shot2.data.image_base64 || shot2.data.screenshot_base64 || "", "base64");

    const textAfterFilter = String(filterClick.data.text_after || "");
    if (!textAfterFilter.includes("NV-H200-SXM") || textAfterFilter.includes("NV-H100-PCI")) {
      throw new Error(`Traditional loop failed to filter NV-H200-SXM: ${textAfterFilter.slice(0, 200)}`);
    }

    // Turn 3: Fill purchase order controls (SKU, Qty=4, CostCenter, Priority freight) & submit
    const orderInputs = [
      ["/input", { ref: refById(snap2.data, "order-sku"), text: "NV-H200-SXM" }],
      ["/input", { ref: refById(snap2.data, "order-qty"), text: "4" }],
      ["/input", { ref: refById(snap2.data, "order-cc"), text: "AI-INFRA-01" }],
      ["/click", { ref: refById(snap2.data, "order-priority") }],
    ];
    for (const [sub, payload] of orderInputs) {
      await postJson(baseUrl, `/session/${sid}${sub}`, payload);
      roundTrips++;
      contextTextBytes += Buffer.byteLength(JSON.stringify(payload));
    }

    const submitClick = await postJson(baseUrl, `/session/${sid}/click`, {
      ref: refById(snap2.data, "order-submit"),
    });
    roundTrips++;
    contextTextBytes += Buffer.byteLength(submitClick.rawResp);

    // Final screenshot verification of confirmed PO receipt (as a visual DOM agent does)
    const shot3 = await postJson(baseUrl, `/session/${sid}/screenshot`, { full_page: false });
    roundTrips++;
    screenshotsTaken++;
    pngBytes += Buffer.byteLength(shot3.data.image_base64 || shot3.data.screenshot_base64 || "", "base64");

    const textAfterOrder = String(submitClick.data.text_after || "");
    if (!textAfterOrder.includes("PO-2026-1001-SXM") || !textAfterOrder.includes("$126450")) {
      throw new Error(`Traditional loop missing PO confirmation: ${textAfterOrder.slice(-240)}`);
    }

    const wallMs = performance.now() - t0;
    const estTokens = Math.ceil(contextTextBytes / 4) + screenshotsTaken * VISION_TOKENS_800X600;
    return {
      ok: true,
      wallMs,
      roundTrips,
      screenshotsTaken,
      payloadBytes: contextTextBytes + pngBytes,
      estTokens,
    };
  } finally {
    await postJson(baseUrl, `/session/${sid}/close`, {}).catch(() => {});
  }
}

// Path B: Native Diting WebMCP over CDP (`WebMCP.enable` + 2 typed `WebMCP.invokeTool` calls)
async function runWebMcpLoop(wsUrl, pageUrl) {
  const t0 = performance.now();
  const ws = new WebSocket(wsUrl);
  let nextId = 1;
  const pending = new Map();
  const tools = new Map();
  const responders = new Map();
  const earlyResponses = new Map();

  await new Promise((resolve, reject) => {
    ws.addEventListener("open", () => resolve(), { once: true });
    ws.addEventListener("error", (e) => reject(e), { once: true });
    ws.addEventListener("message", (ev) => {
      const msg = JSON.parse(String(ev.data));
      if (msg.id !== undefined && pending.has(msg.id)) {
        const p = pending.get(msg.id);
        pending.delete(msg.id);
        if (msg.error) p.reject(new Error(msg.error.message));
        else p.resolve(msg.result || {});
        return;
      }
      if (msg.method === "WebMCP.toolsAdded") {
        for (const t of msg.params?.tools || []) tools.set(t.name, t);
      } else if (msg.method === "WebMCP.toolResponded") {
        const invId = msg.params?.invocationId;
        if (responders.has(invId)) {
          const fn = responders.get(invId);
          responders.delete(invId);
          fn(msg.params);
        } else if (invId) {
          earlyResponses.set(invId, msg.params);
        }
      }
    });
  });

  const send = (method, params = {}, sessionId = undefined) => {
    const id = nextId++;
    const frame = sessionId ? { id, method, params, sessionId } : { id, method, params };
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      ws.send(JSON.stringify(frame));
    });
  };

  let targetId = null;
  try {
    const created = await send("Target.createTarget", { url: "about:blank" });
    targetId = created.targetId;
    const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
    await send("Page.navigate", { url: pageUrl }, sessionId);
    await send(
      "Runtime.evaluate",
      { expression: "new Promise(r => setTimeout(r, 10))", awaitPromise: true },
      sessionId
    );
    await send("WebMCP.enable", {}, sessionId);

    const searchTool = tools.get("search_inventory");
    const orderTool = tools.get("create_purchase_order");
    if (!searchTool || !orderTool) {
      throw new Error(`Expected 2 WebMCP tools, found: ${[...tools.keys()].join(",")}`);
    }

    // Token accounting: LLM sees only the 2 compact tool schemas + 2 call args + 2 JSON outputs
    const schemaJson = JSON.stringify(
      [searchTool, orderTool].map((t) => ({
        name: t.name,
        description: t.description,
        inputSchema: t.inputSchema,
      }))
    );

    const invoke = async (tool, input) => {
      const { invocationId } = await send(
        "WebMCP.invokeTool",
        { frameId: tool.frameId || targetId, toolName: tool.name, input },
        sessionId
      );
      if (earlyResponses.has(invocationId)) {
        const res = earlyResponses.get(invocationId);
        earlyResponses.delete(invocationId);
        return res;
      }
      return await new Promise((resolve) => responders.set(invocationId, resolve));
    };

    const call1Input = { query: "H200", category: "gpu", in_stock_only: true };
    const out1 = await invoke(searchTool, call1Input);
    const parsed1 = JSON.parse(out1.output);
    const matchedSku = parsed1.items?.[0]?.sku;
    if (matchedSku !== "NV-H200-SXM") {
      throw new Error(`WebMCP search_inventory unexpected result: ${out1.output}`);
    }

    const call2Input = {
      sku: matchedSku,
      quantity: 4,
      cost_center: "AI-INFRA-01",
      priority_shipping: true,
    };
    const out2 = await invoke(orderTool, call2Input);
    const parsed2 = JSON.parse(out2.output);
    if (parsed2.status !== "CONFIRMED" || parsed2.total_usd !== 126450) {
      throw new Error(`WebMCP create_purchase_order unexpected result: ${out2.output}`);
    }

    const modelContextText =
      schemaJson +
      JSON.stringify(call1Input) +
      out1.output +
      JSON.stringify(call2Input) +
      out2.output;

    const wallMs = performance.now() - t0;
    return {
      ok: true,
      wallMs,
      roundTrips: 3, // Navigate/Discover + Invoke search_inventory + Invoke create_purchase_order
      screenshotsTaken: 0,
      payloadBytes: Buffer.byteLength(modelContextText, "utf8"),
      estTokens: textTokens(modelContextText),
    };
  } finally {
    if (targetId) await send("Target.closeTarget", { targetId }).catch(() => {});
    ws.close();
  }
}

// Smoke test `mcp_server.mjs` over standard JSON-RPC 2.0 stdio
async function verifyMcpStdioServer(baseUrl, pageUrl) {
  const child = spawn(process.execPath, [path.join(__dirname, "mcp_server.mjs")], {
    env: { ...process.env, DITING_URL: baseUrl, WEBMCP_PAGE_URL: pageUrl },
    stdio: ["pipe", "pipe", "inherit"],
  });
  const rl = readline.createInterface({ input: child.stdout });
  const pending = new Map();
  rl.on("line", (line) => {
    try {
      const msg = JSON.parse(line);
      if (msg.id !== undefined && pending.has(msg.id)) {
        const resolve = pending.get(msg.id);
        pending.delete(msg.id);
        resolve(msg);
      }
    } catch {
      // ignore notifications
    }
  });
  const rpc = (id, method, params = {}) =>
    new Promise((resolve) => {
      pending.set(id, resolve);
      child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
    });

  try {
    const init = await rpc(1, "initialize", {
      protocolVersion: "2024-11-05",
      capabilities: {},
      clientInfo: { name: "bench-smoke", version: "1.0.0" },
    });
    if (!init.result?.serverInfo?.name) throw new Error("MCP initialize failed");

    const list = await rpc(2, "tools/list");
    const names = (list.result?.tools || []).map((t) => t.name);
    if (!names.includes("search_inventory") || !names.includes("create_purchase_order")) {
      throw new Error(`MCP stdio tools/list missing WebMCP tools: ${names.join(",")}`);
    }

    const call = await rpc(3, "tools/call", {
      name: "search_inventory",
      arguments: { query: "NDR", category: "network", in_stock_only: true },
    });
    const body = JSON.parse(call.result.content[0].text);
    if (body.total !== 2) throw new Error(`MCP stdio tools/call unexpected total: ${body.total}`);
    return { ok: true, discoveredTools: names };
  } finally {
    child.stdin.end();
    child.kill("SIGTERM");
  }
}

async function main() {
  const { rounds, ditingBin } = parseArgs();
  if (!fs.existsSync(ditingBin)) {
    throw new Error(`Diting binary not found at ${ditingBin}. Build with cargo build --release.`);
  }

  const { server, url: pageUrl } = await startFixtureServer();
  const { proc, baseUrl, tmpData } = await startDiting(ditingBin);

  try {
    const ver = await (await fetch(`${baseUrl}/json/version`)).json();
    const wsUrl = ver.webSocketDebuggerUrl;

    // Warmup both paths once
    await runTraditionalDomLoop(baseUrl, pageUrl);
    await runWebMcpLoop(wsUrl, pageUrl);

    const domRuns = [];
    const mcpRuns = [];
    for (let i = 0; i < rounds; i++) {
      domRuns.push(await runTraditionalDomLoop(baseUrl, pageUrl));
      mcpRuns.push(await runWebMcpLoop(wsUrl, pageUrl));
    }

    const stdioSmoke = await verifyMcpStdioServer(baseUrl, pageUrl);

    const domMedMs = median(domRuns.map((r) => r.wallMs));
    const mcpMedMs = median(mcpRuns.map((r) => r.wallMs));
    const domTok = domRuns[0].estTokens;
    const mcpTok = mcpRuns[0].estTokens;
    const domBytes = domRuns[0].payloadBytes;
    const mcpBytes = mcpRuns[0].payloadBytes;

    const speedup = (domMedMs / mcpMedMs).toFixed(2);
    const tokenReduction = ((1 - mcpTok / domTok) * 100).toFixed(1);
    const tokenRatio = (domTok / mcpTok).toFixed(1);

    console.log(`# Diting WebMCP vs. Traditional Screenshot+DOM Loop (${rounds} rounds)\n`);
    console.log("| Metric | Traditional (Screenshot + Snapshot + Refs) | Native Diting WebMCP (`<form toolname>` + `modelContext`) | Delta |");
    console.log("| --- | ---: | ---: | ---: |");
    console.log(`| Action Round-Trips | ${domRuns[0].roundTrips} | ${mcpRuns[0].roundTrips} | **${(domRuns[0].roundTrips / mcpRuns[0].roundTrips).toFixed(1)}× fewer** |`);
    console.log(`| Screenshots Decoded | ${domRuns[0].screenshotsTaken} | ${mcpRuns[0].screenshotsTaken} | **0 vision tiles** |`);
    console.log(`| Engine E2E Latency (p50) | ${domMedMs.toFixed(1)} ms | ${mcpMedMs.toFixed(1)} ms | **${speedup}× faster** |`);
    console.log(`| Raw Observation Payload | ${(domBytes / 1024).toFixed(1)} KB | ${(mcpBytes / 1024).toFixed(1)} KB | **${(domBytes / mcpBytes).toFixed(1)}× smaller** |`);
    console.log(`| Est. LLM Context Tokens | ${domTok.toLocaleString("en-US")} tok | ${mcpTok.toLocaleString("en-US")} tok | **-${tokenReduction}% (${tokenRatio}× leaner)** |`);
    console.log(`\nMCP Stdio Bridge Smoke Test: PASS (exposed tools: ${stdioSmoke.discoveredTools.join(", ")})`);
  } finally {
    proc.kill("SIGTERM");
    await new Promise((resolve) => {
      if (proc.exitCode !== null) return resolve();
      const t = setTimeout(() => {
        proc.kill("SIGKILL");
        resolve();
      }, 2000);
      proc.once("exit", () => {
        clearTimeout(t);
        resolve();
      });
    });
    server.close();
    try {
      fs.rmSync(tmpData, { recursive: true, force: true });
    } catch {
      // ignore transient cleanup race
    }
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
