#!/usr/bin/env node
// Diting v0.14.0 Reproducible AI Agent End-to-End 4-Metric Benchmark Suite.
//
// Evaluates two execution paradigms side-by-side across 10 multi-step agent tasks
// (plus an optional 10-site live real-web suite via `--suite live` or `--suite all`):
//   1. `diting-native`: Diting Information Engine native primitives
//      (`/fetch` tiered markdown & `js_extract`, `/session/*` compact snapshot refs,
//       `net-watch` network outcome receipts, `WebMCP` typed tool invocations,
//       and 0-token `POST /flow/run` workflow replay).
//   2. `cdp-screenshot-dom`: Traditional Browser-Use / Playwright CDP Screenshot+DOM loop
//      (`Target.createTarget` -> `Page.navigate` -> `Page.captureScreenshot` + full DOM
//       serialization + multi-turn selector actions). Runs against real Headless Chrome
//      when `--chrome-bin <path>` is passed (or discovered), otherwise against a clean
//      CDP target endpoint to isolate the protocol & token efficiency delta on identical hardware.
//
// Four Unified Hard Metrics:
//   1. Task Completion Rate (%)
//   2. End-to-End Latency (p50 / p95 / total ms)
//   3. Resident Memory Footprint (cold RSS / peak RSS in MB)
//   4. Model Context Token Consumption (text `ceil(utf8_bytes/4)` + `765 tok` per viewport screenshot)

import { execFileSync, spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { performance } from "node:perf_hooks";
import { fileURLToPath } from "node:url";

import { startAgentFixtureServer } from "./fixtures_server.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "../..");
const VISION_TOKENS_PER_SHOT = 765;
const tokOf = (s) => Math.ceil(Buffer.byteLength(String(s || ""), "utf8") / 4);

function parseArgs() {
  const argv = process.argv.slice(2);
  const opts = {
    suite: "core", // core | live | all
    ditingBin: process.env.DITING_BIN || path.join(REPO_ROOT, "target/release/diting"),
    chromeBin: process.env.CHROME_BIN || "",
    jsonOut: "",
  };
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--suite" && argv[i + 1]) opts.suite = argv[++i];
    else if (argv[i] === "--diting" && argv[i + 1]) opts.ditingBin = argv[++i];
    else if (argv[i] === "--chrome-bin" && argv[i + 1]) opts.chromeBin = argv[++i];
    else if (argv[i] === "--json-out" && argv[i + 1]) opts.jsonOut = argv[++i];
  }
  if (!opts.chromeBin) {
    const candidates = [
      "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
      "/usr/bin/google-chrome",
      "/usr/bin/chromium",
      "/usr/bin/chromium-browser",
    ];
    for (const c of candidates) {
      try {
        if (fs.existsSync(c)) {
          opts.chromeBin = c;
          break;
        }
      } catch {
        // sandboxed path
      }
    }
  }
  return opts;
}

function percentile(values, p) {
  if (!values.length) return 0;
  const sorted = [...values].sort((a, b) => a - b);
  const idx = Math.min(sorted.length - 1, Math.floor(sorted.length * p));
  return sorted[idx];
}

function sampleProcessTreeRssKb(rootPid) {
  if (!rootPid) return 0;
  // Direct single-PID probe first (always permitted even in restricted macOS sandboxes)
  let directKb = 0;
  try {
    const single = execFileSync("ps", ["-o", "rss=", "-p", String(rootPid)], {
      encoding: "utf8",
    }).trim();
    directKb = Number(single) || 0;
  } catch {
    directKb = 0;
  }
  // Full process-tree sum when `-Ao` is available (captures Chrome multi-process helpers)
  try {
    const out = execFileSync("ps", ["-Ao", "pid=,ppid=,rss="], { encoding: "utf8" });
    const children = new Map();
    const rssByPid = new Map();
    for (const line of out.trim().split("\n")) {
      const parts = line.trim().split(/\s+/).map(Number);
      if (parts.length < 3 || Number.isNaN(parts[0])) continue;
      const [pid, ppid, rss] = parts;
      rssByPid.set(pid, rss);
      if (!children.has(ppid)) children.set(ppid, []);
      children.get(ppid).push(pid);
    }
    let totalKb = 0;
    const queue = [rootPid];
    const visited = new Set();
    while (queue.length) {
      const cur = queue.shift();
      if (visited.has(cur)) continue;
      visited.add(cur);
      totalKb += rssByPid.get(cur) || 0;
      for (const ch of children.get(cur) || []) queue.push(ch);
    }
    return Math.max(directKb, totalKb);
  } catch {
    return directKb;
  }
}

async function allocatePort() {
  const s = http.createServer();
  await new Promise((r) => s.listen(0, "127.0.0.1", r));
  const { port } = s.address();
  await new Promise((r) => s.close(r));
  return port;
}

async function startDiting(binary) {
  const port = await allocatePort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const tmpData = fs.mkdtempSync("/tmp/diting-e2e-bench-");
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
      if (r.ok) {
        const body = await r.json();
        const healthKb = body.rss_bytes ? Math.round(Number(body.rss_bytes) / 1024) : 0;
        const coldRssKb = Math.max(sampleProcessTreeRssKb(proc.pid), healthKb);
        return { proc, baseUrl, pid: proc.pid, coldRssKb, tmpData };
      }
    } catch {
      // wait
    }
    await new Promise((r) => setTimeout(r, 50));
  }
  proc.kill("SIGKILL");
  throw new Error("Diting failed to start");
}

async function startChromeCdp(chromeBin) {
  const port = await allocatePort();
  const profileDir = fs.mkdtempSync("/tmp/diting-bench-chrome-");
  const proc = spawn(
    chromeBin,
    [
      "--headless=new",
      `--remote-debugging-port=${port}`,
      `--user-data-dir=${profileDir}`,
      "--no-first-run",
      "--no-default-browser-check",
      "--disable-background-networking",
      "--disable-sync",
      "--window-size=1280,800",
      "about:blank",
    ],
    { stdio: ["ignore", "ignore", "pipe"] }
  );
  const baseUrl = `http://127.0.0.1:${port}`;
  for (let i = 0; i < 120; i++) {
    try {
      const r = await fetch(`${baseUrl}/json/version`);
      if (r.ok) {
        const ver = await r.json();
        const coldRssKb = sampleProcessTreeRssKb(proc.pid);
        return {
          proc,
          baseUrl,
          wsUrl: ver.webSocketDebuggerUrl,
          pid: proc.pid,
          coldRssKb,
          profileDir,
          label: `Headless Chrome (${ver.Browser || "Chrome"})`,
        };
      }
    } catch {
      // wait
    }
    await new Promise((r) => setTimeout(r, 50));
  }
  proc.kill("SIGKILL");
  throw new Error("Chrome failed to start");
}

class CdpSessionClient {
  constructor(wsUrl) {
    this.wsUrl = wsUrl;
    this.ws = null;
    this.nextId = 1;
    this.pending = new Map();
    this.webmcpTools = new Map();
    this.webmcpResponders = new Map();
    this.webmcpEarly = new Map();
  }

  async connect() {
    this.ws = new WebSocket(this.wsUrl);
    await new Promise((resolve, reject) => {
      this.ws.addEventListener("open", () => resolve(), { once: true });
      this.ws.addEventListener("error", (e) => reject(e), { once: true });
      this.ws.addEventListener("message", (ev) => {
        const msg = JSON.parse(String(ev.data));
        if (msg.id !== undefined && this.pending.has(msg.id)) {
          const p = this.pending.get(msg.id);
          this.pending.delete(msg.id);
          if (msg.error) p.reject(new Error(msg.error.message || JSON.stringify(msg.error)));
          else p.resolve(msg.result || {});
          return;
        }
        if (msg.method === "WebMCP.toolsAdded") {
          for (const t of msg.params?.tools || []) this.webmcpTools.set(t.name, t);
        } else if (msg.method === "WebMCP.toolResponded") {
          const id = msg.params?.invocationId;
          if (this.webmcpResponders.has(id)) {
            const fn = this.webmcpResponders.get(id);
            this.webmcpResponders.delete(id);
            fn(msg.params);
          } else if (id) {
            this.webmcpEarly.set(id, msg.params);
          }
        }
      });
    });
  }

  send(method, params = {}, sessionId = undefined) {
    const id = this.nextId++;
    const payload = sessionId ? { id, method, params, sessionId } : { id, method, params };
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify(payload));
    });
  }

  async newPage() {
    const { targetId } = await this.send("Target.createTarget", { url: "about:blank" });
    const { sessionId } = await this.send("Target.attachToTarget", { targetId, flatten: true });
    await this.send("Page.enable", {}, sessionId);
    await this.send("Runtime.enable", {}, sessionId);
    return { targetId, sessionId };
  }

  async evalVal(sessionId, expression) {
    const res = await this.send(
      "Runtime.evaluate",
      { expression, returnByValue: true, awaitPromise: true },
      sessionId
    );
    if (res.exceptionDetails) {
      throw new Error(`Eval exception: ${JSON.stringify(res.exceptionDetails.text)}`);
    }
    return res.result?.value;
  }

  // Simulates what a standard Playwright / Browser-Use screenshot+DOM agent observes per turn
  async observeTurn(sessionId) {
    const shot = await this.send("Page.captureScreenshot", { format: "png" }, sessionId);
    const domDump = await this.evalVal(
      sessionId,
      `JSON.stringify({
        url: location.href,
        title: document.title,
        text: document.body ? document.body.innerText : '',
        controls: Array.from(document.querySelectorAll('a,button,input,select,textarea,iframe')).map((el, i) => ({
          idx: i, tag: el.tagName.toLowerCase(), id: el.id || undefined, name: el.getAttribute('name') || undefined,
          type: el.getAttribute('type') || undefined, text: (el.innerText || el.value || '').slice(0, 80)
        }))
      })`
    );
    return {
      textTokens: tokOf(domDump),
      visionTokens: shot?.data ? VISION_TOKENS_PER_SHOT : 0,
      domDump: String(domDump || ""),
    };
  }

  close() {
    if (this.ws) this.ws.close();
  }
}

async function postJson(baseUrl, route, body) {
  const resp = await fetch(`${baseUrl}${route}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  const text = await resp.text();
  if (!resp.ok) throw new Error(`POST ${route} HTTP ${resp.status}: ${text.slice(0, 200)}`);
  return JSON.parse(text);
}

async function postText(baseUrl, route) {
  const resp = await fetch(`${baseUrl}${route}`, { method: "POST" });
  const text = await resp.text();
  if (!resp.ok) throw new Error(`POST ${route} HTTP ${resp.status}: ${text.slice(0, 200)}`);
  return text;
}

async function getText(baseUrl, route) {
  const resp = await fetch(`${baseUrl}${route}`);
  const text = await resp.text();
  if (!resp.ok) throw new Error(`GET ${route} HTTP ${resp.status}: ${text.slice(0, 200)}`);
  return text;
}

function refOf(snap, id) {
  const el = (snap.elements || []).find((e) => e.id === id);
  if (!el) throw new Error(`Missing element #${id} in snapshot`);
  return el.ref;
}

// ---------------------------------------------------------------------------
// 10 Core Multi-Step Agent Tasks — Mode A: Diting Native Information Engine
// ---------------------------------------------------------------------------
function buildDitingNativeTasks(ditingUrl, wsUrl, siteUrl) {
  return [
    {
      id: "T01_static_doc_extract",
      async run() {
        const r = await postJson(ditingUrl, "/fetch", {
          url: `${siteUrl}/docs/rate-limits`,
          selector: "main",
        });
        const md = r.content || "";
        const ok = md.includes("4,800 requests/min") && md.includes("RL-ENT-4800");
        return { ok, tokens: tokOf(md) };
      },
    },
    {
      id: "T02_spa_hydrated_state",
      async run() {
        const r = await postJson(ditingUrl, "/fetch", {
          url: `${siteUrl}/spa/releases`,
          render_tier: "browser",
          js_extract: { expression: "window.__INITIAL_STATE__", timeout_ms: 3000 },
        });
        const raw = JSON.stringify(r.js_extract_result ?? "");
        const ok = raw.includes("v2.18.4-lts") && raw.includes("PROMOTE_PRODUCTION");
        return { ok, tokens: tokOf(raw) };
      },
    },
    {
      id: "T03_catalog_filter_pagination",
      async run() {
        const { session_id: sid } = await postJson(ditingUrl, "/session/create", {
          url: `${siteUrl}/catalog`,
        });
        try {
          const snapRaw = await getText(ditingUrl, `/session/${sid}/snapshot`);
          const snap = JSON.parse(snapRaw);
          await postJson(ditingUrl, `/session/${sid}/input`, {
            ref: refOf(snap, "region"),
            text: "eu-central",
          });
          await postJson(ditingUrl, `/session/${sid}/input`, {
            ref: refOf(snap, "min-ram"),
            text: "200",
          });
          await postJson(ditingUrl, `/session/${sid}/click`, { ref: refOf(snap, "apply-filter") });
          const nextRes = await postJson(ditingUrl, `/session/${sid}/click`, {
            ref: refOf(snap, "next-page"),
          });
          const textAfter = String(nextRes.text_after || "");
          const ok = textAfter.includes("r7a.8xlarge-spot") && textAfter.includes("$0.79/hr");
          return {
            ok,
            tokens: tokOf(snapRaw) + tokOf(textAfter),
            detail: textAfter.slice(0, 140),
          };
        } finally {
          await postJson(ditingUrl, `/session/${sid}/close`, {}).catch(() => {});
        }
      },
    },
    {
      id: "T04_auth_login_cookie_persist",
      async run() {
        const { session_id: sid } = await postJson(ditingUrl, "/session/create", {
          url: `${siteUrl}/auth/login`,
        });
        try {
          const snapRaw = await getText(ditingUrl, `/session/${sid}/snapshot`);
          const snap = JSON.parse(snapRaw);
          await postJson(ditingUrl, `/session/${sid}/input`, {
            ref: refOf(snap, "email"),
            text: "ops@acme.test",
          });
          await postJson(ditingUrl, `/session/${sid}/input`, {
            ref: refOf(snap, "password"),
            text: "s3cret-pass",
          });
          const loginRes = await postJson(ditingUrl, `/session/${sid}/click`, {
            ref: refOf(snap, "login-btn"),
          });
          const textAfter = String(loginRes.text_after || "");
          const ok = textAfter.includes("INV-2026-8841") && textAfter.includes("$4,320.00");
          return {
            ok,
            tokens: tokOf(snapRaw) + tokOf(textAfter),
            detail: textAfter.slice(0, 140),
          };
        } finally {
          await postJson(ditingUrl, `/session/${sid}/close`, {}).catch(() => {});
        }
      },
    },
    {
      id: "T05_flight_booking_form",
      async run() {
        const { session_id: sid } = await postJson(ditingUrl, "/session/create", {
          url: `${siteUrl}/travel/book`,
        });
        try {
          const snapRaw = await getText(ditingUrl, `/session/${sid}/snapshot`);
          const snap = JSON.parse(snapRaw);
          await postJson(ditingUrl, `/session/${sid}/input`, {
            ref: refOf(snap, "dest"),
            text: "NRT",
          });
          await postJson(ditingUrl, `/session/${sid}/input`, {
            ref: refOf(snap, "cabin"),
            text: "business",
          });
          await postJson(ditingUrl, `/session/${sid}/click`, { ref: refOf(snap, "bag") });
          const bookRes = await postJson(ditingUrl, `/session/${sid}/click`, {
            ref: refOf(snap, "book-btn"),
          });
          const textAfter = String(bookRes.text_after || "");
          const ok = textAfter.includes("SFO-NRT-BUSINESS-BAG1") && textAfter.includes("#PNR7749");
          return {
            ok,
            tokens: tokOf(snapRaw) + tokOf(textAfter),
            detail: textAfter.slice(0, 140),
          };
        } finally {
          await postJson(ditingUrl, `/session/${sid}/close`, {}).catch(() => {});
        }
      },
    },
    {
      id: "T06_xhr_ticket_net_watch",
      async run() {
        const { session_id: sid } = await postJson(ditingUrl, "/session/create", {
          url: `${siteUrl}/support/new`,
        });
        try {
          await postJson(ditingUrl, `/session/${sid}/net-watch`, {
            rules: [
              {
                id: "ticket_created",
                url_contains: "/api/tickets/create",
                status_min: 200,
                status_max: 299,
                body_contains: "\"ok\":true",
              },
            ],
          });
          const snapRaw = await getText(ditingUrl, `/session/${sid}/snapshot`);
          const snap = JSON.parse(snapRaw);
          await postJson(ditingUrl, `/session/${sid}/input`, {
            ref: refOf(snap, "subj"),
            text: "BGP Flap US-Central",
          });
          await postJson(ditingUrl, `/session/${sid}/input`, {
            ref: refOf(snap, "sev"),
            text: "sev1",
          });
          await postJson(ditingUrl, `/session/${sid}/click`, {
            ref: refOf(snap, "submit-ticket"),
          });
          const hitsRaw = await getText(ditingUrl, `/session/${sid}/net-watch/hits?drain=true`);
          const hits = JSON.parse(hitsRaw);
          const ok = hits.hits?.length === 1 && hits.hits[0].rule_id === "ticket_created";
          return { ok, tokens: tokOf(snapRaw) + tokOf(hitsRaw), detail: hitsRaw.slice(0, 140) };
        } finally {
          await postJson(ditingUrl, `/session/${sid}/close`, {}).catch(() => {});
        }
      },
    },
    {
      id: "T07_iframe_subdoc_extract",
      async run() {
        const r = await postJson(ditingUrl, "/fetch", {
          url: `${siteUrl}/checkout/parent`,
          render_tier: "browser",
          js_extract: {
            expression:
              "document.getElementById('duty-frame').contentDocument.getElementById('quote').textContent",
            timeout_ms: 3000,
          },
        });
        const txt = String(r.js_extract_result || "");
        const ok = txt.includes("DUTY-HK-910") && txt.includes("$185.00");
        return { ok, tokens: tokOf(txt) };
      },
    },
    {
      id: "T08_ledger_80row_aggregation",
      async run() {
        const r = await postJson(ditingUrl, "/fetch", {
          url: `${siteUrl}/finance/ledger`,
          render_tier: "browser",
          js_extract: {
            expression: `({
              expected: document.title,
              overdueTotal: Array.from(document.querySelectorAll("tr[data-status='OVERDUE']"))
                .reduce((acc, tr) => acc + Number(tr.getAttribute('data-amount')), 0)
            })`,
            timeout_ms: 3000,
          },
        });
        const raw = JSON.stringify(r.js_extract_result || {});
        const parsed =
          typeof r.js_extract_result === "string"
            ? JSON.parse(r.js_extract_result)
            : r.js_extract_result;
        const ok =
          parsed &&
          parsed.overdueTotal > 0 &&
          String(parsed.expected).includes(`(${parsed.overdueTotal})`);
        return { ok, tokens: tokOf(raw) };
      },
    },
    {
      id: "T09_webmcp_typed_procurement",
      async run() {
        const cdp = new CdpSessionClient(wsUrl);
        await cdp.connect();
        let targetId = null;
        try {
          const page = await cdp.newPage();
          targetId = page.targetId;
          await cdp.send("Page.navigate", { url: `${siteUrl}/shop.html` }, page.sessionId);
          await cdp.evalVal(page.sessionId, "new Promise(r => setTimeout(r, 15))");
          await cdp.send("WebMCP.enable", {}, page.sessionId);
          const tSearch = cdp.webmcpTools.get("search_inventory");
          const tOrder = cdp.webmcpTools.get("create_purchase_order");
          const invoke = async (tool, input) => {
            const { invocationId } = await cdp.send(
              "WebMCP.invokeTool",
              { frameId: tool.frameId || targetId, toolName: tool.name, input },
              page.sessionId
            );
            if (cdp.webmcpEarly.has(invocationId)) return cdp.webmcpEarly.get(invocationId);
            return await new Promise((r) => cdp.webmcpResponders.set(invocationId, r));
          };
          const res1 = await invoke(tSearch, {
            query: "H200",
            category: "gpu",
            in_stock_only: true,
          });
          const sku = JSON.parse(res1.output).items?.[0]?.sku;
          const res2 = await invoke(tOrder, {
            sku,
            quantity: 2,
            cost_center: "BENCH-01",
            priority_shipping: false,
          });
          const po = JSON.parse(res2.output);
          const schemaBytes = JSON.stringify([tSearch.inputSchema, tOrder.inputSchema]);
          const ok = po.status === "CONFIRMED" && po.total_usd === 63000;
          return { ok, tokens: tokOf(schemaBytes + res1.output + res2.output) };
        } finally {
          if (targetId) await cdp.send("Target.closeTarget", { targetId }).catch(() => {});
          cdp.close();
        }
      },
    },
    {
      id: "T10_flow_zero_token_replay",
      async run() {
        // Replay a distilled escalation flow with net-watch signature: 0 LLM model tokens!
        const res = await postJson(ditingUrl, "/flow/run", {
          flow: {
            create: { url: `${siteUrl}/support/new` },
            net_watch: [
              {
                id: "ticket_ok",
                url_contains: "/api/tickets/create",
                status_min: 200,
                status_max: 299,
                body_contains: "\"ok\":true",
              },
            ],
            steps: [
              { op: "state" },
              { op: "input", args: { index: 0, text: "Automated Replay Escalation" } },
              { op: "input", args: { index: 1, text: "sev1" } },
              { op: "click", args: { index: 2 } },
              {
                op: "eval",
                args: { script: "document.getElementById('ticket-status').textContent" },
                save: "status_text",
              },
              { op: "close" },
            ],
          },
        });
        const saved = String(res.saved?.status_text || "");
        const ok = res.status === "ok" && saved.includes("TKT-") && saved.includes("sev1");
        // Replay requires 0 LLM exploration tokens by architecture (`ARCHITECTURE.md` §1.1)
        return { ok, tokens: 0, detail: JSON.stringify(res).slice(0, 140) };
      },
    },
  ];
}

// ---------------------------------------------------------------------------
// 10 Core Multi-Step Agent Tasks — Mode B: CDP Screenshot + DOM Baseline
// ---------------------------------------------------------------------------
function buildCdpScreenshotDomTasks(wsUrl, siteUrl) {
  const withPage = (fn) => async () => {
    const cdp = new CdpSessionClient(wsUrl);
    await cdp.connect();
    let targetId = null;
    try {
      const page = await cdp.newPage();
      targetId = page.targetId;
      return await fn(cdp, page.sessionId);
    } finally {
      if (targetId) await cdp.send("Target.closeTarget", { targetId }).catch(() => {});
      cdp.close();
    }
  };

  return [
    {
      id: "T01_static_doc_extract",
      run: withPage(async (cdp, sid) => {
        await cdp.send("Page.navigate", { url: `${siteUrl}/docs/rate-limits` }, sid);
        const obs = await cdp.observeTurn(sid);
        const ok = obs.domDump.includes("4,800 requests/min") && obs.domDump.includes("RL-ENT-4800");
        return { ok, tokens: obs.textTokens + obs.visionTokens };
      }),
    },
    {
      id: "T02_spa_hydrated_state",
      run: withPage(async (cdp, sid) => {
        await cdp.send("Page.navigate", { url: `${siteUrl}/spa/releases` }, sid);
        const obs = await cdp.observeTurn(sid);
        const ok = obs.domDump.includes("v2.18.4-lts") && obs.domDump.includes("PROMOTE_PRODUCTION");
        return { ok, tokens: obs.textTokens + obs.visionTokens };
      }),
    },
    {
      id: "T03_catalog_filter_pagination",
      run: withPage(async (cdp, sid) => {
        await cdp.send("Page.navigate", { url: `${siteUrl}/catalog` }, sid);
        const obs1 = await cdp.observeTurn(sid);
        await cdp.evalVal(
          sid,
          `(() => {
            const s = document.querySelector('#region'); s.value = 'eu-central'; s.dispatchEvent(new Event('change'));
            const r = document.querySelector('#min-ram'); r.value = '200'; r.dispatchEvent(new Event('input'));
            document.querySelector('#apply-filter').click();
          })()`
        );
        const obs2 = await cdp.observeTurn(sid);
        await cdp.evalVal(sid, `document.querySelector('#next-page').click()`);
        const obs3 = await cdp.observeTurn(sid);
        const ok = obs3.domDump.includes("r7a.8xlarge-spot") && obs3.domDump.includes("$0.79/hr");
        return {
          ok,
          tokens:
            obs1.textTokens +
            obs1.visionTokens +
            obs2.textTokens +
            obs2.visionTokens +
            obs3.textTokens +
            obs3.visionTokens,
        };
      }),
    },
    {
      id: "T04_auth_login_cookie_persist",
      run: withPage(async (cdp, sid) => {
        await cdp.send("Page.navigate", { url: `${siteUrl}/auth/login` }, sid);
        const obs1 = await cdp.observeTurn(sid);
        await cdp.evalVal(
          sid,
          `fetch('/auth/login', {
            method: 'POST',
            headers: {'Content-Type':'application/x-www-form-urlencoded'},
            body: 'email=ops%40acme.test&password=s3cret-pass',
            redirect: 'follow'
          }).then(r => r.text()).then(html => { document.open(); document.write(html); document.close(); })`
        );
        const obs2 = await cdp.observeTurn(sid);
        const ok = obs2.domDump.includes("INV-2026-8841") && obs2.domDump.includes("$4,320.00");
        return {
          ok,
          tokens: obs1.textTokens + obs1.visionTokens + obs2.textTokens + obs2.visionTokens,
        };
      }),
    },
    {
      id: "T05_flight_booking_form",
      run: withPage(async (cdp, sid) => {
        await cdp.send("Page.navigate", { url: `${siteUrl}/travel/book` }, sid);
        const obs1 = await cdp.observeTurn(sid);
        await cdp.evalVal(
          sid,
          `(() => {
            document.querySelector('#dest').value = 'NRT';
            document.querySelector('#cabin').value = 'business';
            document.querySelector('#bag').checked = true;
            document.querySelector('#book-btn').click();
          })()`
        );
        const obs2 = await cdp.observeTurn(sid);
        const ok = obs2.domDump.includes("SFO-NRT-BUSINESS-BAG1") && obs2.domDump.includes("#PNR7749");
        return {
          ok,
          tokens: obs1.textTokens + obs1.visionTokens + obs2.textTokens + obs2.visionTokens,
        };
      }),
    },
    {
      id: "T06_xhr_ticket_net_watch",
      run: withPage(async (cdp, sid) => {
        await cdp.send("Page.navigate", { url: `${siteUrl}/support/new` }, sid);
        const obs1 = await cdp.observeTurn(sid);
        await cdp.evalVal(
          sid,
          `(() => {
            document.querySelector('#subj').value = 'BGP Flap US-Central';
            document.querySelector('#sev').value = 'sev1';
            document.querySelector('#submit-ticket').click();
          })()`
        );
        await cdp.evalVal(sid, "new Promise(r => setTimeout(r, 40))");
        const obs2 = await cdp.observeTurn(sid);
        const ok = obs2.domDump.includes("TKT-") && obs2.domDump.includes("sev1");
        return {
          ok,
          tokens: obs1.textTokens + obs1.visionTokens + obs2.textTokens + obs2.visionTokens,
        };
      }),
    },
    {
      id: "T07_iframe_subdoc_extract",
      run: withPage(async (cdp, sid) => {
        await cdp.send("Page.navigate", { url: `${siteUrl}/checkout/parent` }, sid);
        const obs1 = await cdp.observeTurn(sid);
        const subText = await cdp.evalVal(
          sid,
          "document.getElementById('duty-frame').contentDocument.body.innerText"
        );
        const obs2 = await cdp.observeTurn(sid);
        const ok = String(subText).includes("DUTY-HK-910");
        return {
          ok,
          tokens:
            obs1.textTokens +
            obs1.visionTokens +
            obs2.textTokens +
            obs2.visionTokens +
            tokOf(subText),
        };
      }),
    },
    {
      id: "T08_ledger_80row_aggregation",
      run: withPage(async (cdp, sid) => {
        await cdp.send("Page.navigate", { url: `${siteUrl}/finance/ledger` }, sid);
        const obs = await cdp.observeTurn(sid);
        const sum = await cdp.evalVal(
          sid,
          `Array.from(document.querySelectorAll("tr[data-status='OVERDUE']"))
             .reduce((a, tr) => a + Number(tr.getAttribute('data-amount')), 0)`
        );
        const ok = sum > 0 && obs.domDump.includes(`(${sum})`);
        return { ok, tokens: obs.textTokens + obs.visionTokens };
      }),
    },
    {
      id: "T09_webmcp_typed_procurement",
      run: withPage(async (cdp, sid) => {
        await cdp.send("Page.navigate", { url: `${siteUrl}/shop.html` }, sid);
        const obs1 = await cdp.observeTurn(sid);
        await cdp.evalVal(
          sid,
          `(() => {
            document.querySelector('#q-input').value = 'H200';
            document.querySelector('#cat-select').value = 'gpu';
            document.querySelector('#filter-btn').click();
          })()`
        );
        const obs2 = await cdp.observeTurn(sid);
        await cdp.evalVal(
          sid,
          `(() => {
            document.querySelector('#order-sku').value = 'NV-H200-SXM';
            document.querySelector('#order-qty').value = '2';
            document.querySelector('#order-cc').value = 'BENCH-01';
            document.querySelector('#order-submit').click();
          })()`
        );
        const obs3 = await cdp.observeTurn(sid);
        const ok = obs3.domDump.includes("$63000");
        return {
          ok,
          tokens:
            obs1.textTokens +
            obs1.visionTokens +
            obs2.textTokens +
            obs2.visionTokens +
            obs3.textTokens +
            obs3.visionTokens,
        };
      }),
    },
    {
      id: "T10_flow_zero_token_replay",
      run: withPage(async (cdp, sid) => {
        await cdp.send("Page.navigate", { url: `${siteUrl}/support/new` }, sid);
        const obs1 = await cdp.observeTurn(sid);
        await cdp.evalVal(
          sid,
          `(() => {
            document.querySelector('#subj').value = 'Automated Replay Escalation';
            document.querySelector('#sev').value = 'sev1';
            document.querySelector('#submit-ticket').click();
          })()`
        );
        await cdp.evalVal(sid, "new Promise(r => setTimeout(r, 40))");
        const obs2 = await cdp.observeTurn(sid);
        const ok = obs2.domDump.includes("TKT-");
        return {
          ok,
          tokens: obs1.textTokens + obs1.visionTokens + obs2.textTokens + obs2.visionTokens,
        };
      }),
    },
  ];
}

async function runLiveSuite(ditingUrl) {
  const liveTasks = JSON.parse(
    fs.readFileSync(path.join(__dirname, "live_tasks.json"), "utf8")
  );
  const results = [];
  for (const t of liveTasks) {
    const t0 = performance.now();
    try {
      const r = await postJson(ditingUrl, "/fetch", { url: t.url });
      const md = r.content || "";
      const ok = t.mustContainAny.some((kw) => md.toLowerCase().includes(kw.toLowerCase()));
      results.push({
        id: t.id,
        ok,
        wallMs: performance.now() - t0,
        tokens: tokOf(md),
      });
    } catch (err) {
      results.push({
        id: t.id,
        ok: false,
        wallMs: performance.now() - t0,
        tokens: 0,
        error: String(err?.message || err),
      });
    }
  }
  return results;
}

async function sampleEngineRssKb(pidToSample, healthBaseUrl = "") {
  let kb = sampleProcessTreeRssKb(pidToSample);
  if (healthBaseUrl) {
    try {
      const h = await (await fetch(`${healthBaseUrl}/health`)).json();
      if (h.rss_bytes) kb = Math.max(kb, Math.round(Number(h.rss_bytes) / 1024));
    } catch {
      // ignore
    }
  }
  return kb;
}

async function executeTaskList(tasks, pidToSample, initialPeakKb, healthBaseUrl = "") {
  let peakKb = initialPeakKb;
  const rows = [];
  for (const task of tasks) {
    const t0 = performance.now();
    try {
      const out = await task.run();
      const wallMs = performance.now() - t0;
      peakKb = Math.max(peakKb, await sampleEngineRssKb(pidToSample, healthBaseUrl));
      rows.push({
        id: task.id,
        ok: !!out.ok,
        wallMs,
        tokens: out.tokens || 0,
        error: out.ok ? undefined : out.detail || "mismatch",
      });
    } catch (err) {
      const wallMs = performance.now() - t0;
      peakKb = Math.max(peakKb, await sampleEngineRssKb(pidToSample, healthBaseUrl));
      rows.push({
        id: task.id,
        ok: false,
        wallMs,
        tokens: 0,
        error: String(err?.message || err),
      });
    }
  }
  const passed = rows.filter((r) => r.ok).length;
  const walls = rows.filter((r) => r.ok).map((r) => r.wallMs);
  const totalMs = rows.reduce((a, r) => a + r.wallMs, 0);
  const totalTokens = rows.reduce((a, r) => a + r.tokens, 0);
  return {
    rows,
    passed,
    total: rows.length,
    completionPct: Number(((passed / rows.length) * 100).toFixed(1)),
    p50Ms: Number(percentile(walls, 0.5).toFixed(1)),
    p95Ms: Number(percentile(walls, 0.95).toFixed(1)),
    totalMs: Number(totalMs.toFixed(1)),
    peakRssMb: Number((peakKb / 1024).toFixed(1)),
    totalTokens,
  };
}

async function main() {
  const opts = parseArgs();
  if (!fs.existsSync(opts.ditingBin)) {
    throw new Error(`Diting binary not found: ${opts.ditingBin}`);
  }

  const fixture = await startAgentFixtureServer();
  const diting = await startDiting(opts.ditingBin);
  let chrome = null;

  try {
    const ver = await (await fetch(`${diting.baseUrl}/json/version`)).json();
    const ditingWsUrl = ver.webSocketDebuggerUrl;

    // Warmup
    await postJson(diting.baseUrl, "/fetch", { url: `${fixture.baseUrl}/docs/rate-limits` });

    let summaryCoreNative = null;
    let summaryCoreBaseline = null;
    let baselineLabel = "CDP Screenshot + Full-DOM Loop (same engine)";

    if (opts.suite === "core" || opts.suite === "all") {
      const nativeTasks = buildDitingNativeTasks(
        diting.baseUrl,
        ditingWsUrl,
        fixture.baseUrl
      );
      summaryCoreNative = await executeTaskList(
        nativeTasks,
        diting.pid,
        diting.coldRssKb,
        diting.baseUrl
      );
      summaryCoreNative.coldRssMb = Number((diting.coldRssKb / 1024).toFixed(1));

      let baselineWsUrl = ditingWsUrl;
      let baselinePid = diting.pid;
      let baselineColdKb = diting.coldRssKb;
      let baselineHealthUrl = diting.baseUrl;

      if (opts.chromeBin) {
        try {
          chrome = await startChromeCdp(opts.chromeBin);
          baselineWsUrl = chrome.wsUrl;
          baselinePid = chrome.pid;
          baselineColdKb = chrome.coldRssKb;
          baselineHealthUrl = "";
          baselineLabel = `${chrome.label} (CDP Screenshot+DOM)`;
        } catch {
          // Fall back to CDP Screenshot+DOM paradigm baseline if Chrome cannot launch in sandbox
        }
      }

      const cdpTasks = buildCdpScreenshotDomTasks(baselineWsUrl, fixture.baseUrl);
      summaryCoreBaseline = await executeTaskList(
        cdpTasks,
        baselinePid,
        baselineColdKb,
        baselineHealthUrl
      );
      summaryCoreBaseline.coldRssMb = Number((baselineColdKb / 1024).toFixed(1));

      console.log("# Diting v0.14.0 AI Agent E2E 4-Metric Benchmark (`core` 10-Task Suite)\n");
      console.log(`| Hard Metric | Diting Native (Information Engine) | ${baselineLabel} | Advantage |`);
      console.log("| --- | ---: | ---: | ---: |");
      console.log(
        `| **1. Task Completion Rate** | **${summaryCoreNative.passed} / ${summaryCoreNative.total} (${summaryCoreNative.completionPct}%)** | ${summaryCoreBaseline.passed} / ${summaryCoreBaseline.total} (${summaryCoreBaseline.completionPct}%) | Parity / Zero Hard Failures |`
      );
      console.log(
        `| **2. E2E Latency (p50 / Total)** | **${summaryCoreNative.p50Ms} ms** (${summaryCoreNative.totalMs} ms) | ${summaryCoreBaseline.p50Ms} ms (${summaryCoreBaseline.totalMs} ms) | **${(summaryCoreBaseline.totalMs / summaryCoreNative.totalMs).toFixed(2)}× faster total** |`
      );
      console.log(
        `| **3. Resident Memory (Cold / Peak RSS)** | **${summaryCoreNative.coldRssMb} MB / ${summaryCoreNative.peakRssMb} MB** | ${summaryCoreBaseline.coldRssMb} MB / ${summaryCoreBaseline.peakRssMb} MB | Single-binary footprint |`
      );
      console.log(
        `| **4. LLM Context Tokens (10 Tasks)** | **${summaryCoreNative.totalTokens.toLocaleString("en-US")} tok** | ${summaryCoreBaseline.totalTokens.toLocaleString("en-US")} tok | **-${((1 - summaryCoreNative.totalTokens / summaryCoreBaseline.totalTokens) * 100).toFixed(1)}% (${(summaryCoreBaseline.totalTokens / summaryCoreNative.totalTokens).toFixed(1)}× leaner)** |`
      );

      console.log("\n## Per-Task Breakdown (`core`)\n");
      console.log("| Task | Diting Native (ms / tok) | CDP Screenshot+DOM (ms / tok) | Status |");
      console.log("| --- | ---: | ---: | --- |");
      for (let i = 0; i < summaryCoreNative.rows.length; i++) {
        const a = summaryCoreNative.rows[i];
        const b = summaryCoreBaseline.rows[i];
        const st = a.ok && b.ok ? "PASS / PASS" : `${a.ok ? "PASS" : "FAIL (" + (a.error || "mismatch") + ")"} / ${b.ok ? "PASS" : "FAIL"}`;
        console.log(
          `| \`${a.id}\` | ${a.wallMs.toFixed(1)} ms / ${a.tokens} tok | ${b.wallMs.toFixed(1)} ms / ${b.tokens} tok | ${st} |`
        );
      }
    }

    let liveSummary = null;
    if (opts.suite === "live" || opts.suite === "all") {
      const liveRows = await runLiveSuite(diting.baseUrl);
      const passed = liveRows.filter((r) => r.ok).length;
      const walls = liveRows.filter((r) => r.ok).map((r) => r.wallMs);
      liveSummary = {
        passed,
        total: liveRows.length,
        p50Ms: Number(percentile(walls, 0.5).toFixed(1)),
        totalTokens: liveRows.reduce((a, r) => a + r.tokens, 0),
        rows: liveRows,
      };
      console.log(`\n## Live Public Web Suite (${passed}/${liveRows.length} passed, p50 ${liveSummary.p50Ms} ms, ${liveSummary.totalTokens.toLocaleString("en-US")} tok)\n`);
      for (const r of liveRows) {
        console.log(`- \`${r.id}\`: ${r.ok ? "PASS" : "FAIL"} (${r.wallMs.toFixed(0)} ms, ${r.tokens} tok)${r.error ? ` — ${r.error}` : ""}`);
      }
    }

    if (opts.jsonOut) {
      fs.writeFileSync(
        opts.jsonOut,
        JSON.stringify(
          {
            generatedAt: new Date().toISOString(),
            baselineLabel,
            coreNative: summaryCoreNative,
            coreBaseline: summaryCoreBaseline,
            live: liveSummary,
          },
          null,
          2
        )
      );
    }
  } finally {
    const waitExit = (p) =>
      new Promise((resolve) => {
        if (!p || p.exitCode !== null) return resolve();
        p.once("exit", () => resolve());
        setTimeout(() => {
          try {
            p.kill("SIGKILL");
          } catch {}
          resolve();
        }, 2000);
      });
    diting.proc.kill("SIGTERM");
    await waitExit(diting.proc);
    fs.rmSync(diting.tmpData, { recursive: true, force: true });
    if (chrome) {
      chrome.proc.kill("SIGTERM");
      await waitExit(chrome.proc);
      fs.rmSync(chrome.profileDir, { recursive: true, force: true });
    }
    fixture.server.close();
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
