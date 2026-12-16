#!/usr/bin/env node
// Reproducible 3-Way Local Agent Benchmark:
//   Headless Chrome  vs  Lightpanda  vs  Diting (CDP & Native Info Engine)
//
// Zero npm dependencies (Node.js 22+ built-in WebSocket + fetch).
// Reuses the deterministic offline 10-task agent fixture server
// (`bench/agent-e2e/fixtures_server.mjs`) so every number is 100% locally
// reproducible with zero external network variance, plus an optional `--live`
// public-web markdown/text fetch benchmark.
//
// Usage:
//   node bench/three_way_agent_race.mjs --diting /path/to/diting
//   node bench/three_way_agent_race.mjs --diting ./target/release/diting --live --json-out bench/results/three-way-latest.json

import { execFileSync, spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { performance } from "node:perf_hooks";
import { fileURLToPath } from "node:url";

import { startAgentFixtureServer } from "./agent-e2e/fixtures_server.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "..");
const VISION_TOKENS_PER_SHOT = 765;
const tokOf = (s) => Math.ceil(Buffer.byteLength(String(s || ""), "utf8") / 4);

const LIVE_URLS = [
  "https://example.com/",
  "https://diting.aginx.net/",
  "https://diting.aginx.net/wpt.html",
  "https://www.rust-lang.org/",
  "https://blog.rust-lang.org/",
  "https://news.ycombinator.com/",
];

function whichSync(cmd) {
  try {
    return execFileSync("which", [cmd], { encoding: "utf8" }).trim();
  } catch {
    return "";
  }
}

function parseArgs() {
  const argv = process.argv.slice(2);
  const opts = {
    ditingBin: process.env.DITING_BIN || path.join(REPO_ROOT, "target/release/diting"),
    chromeBin: process.env.CHROME_BIN || "",
    lightpandaBin: process.env.LIGHTPANDA_BIN || "",
    coldRuns: 3,
    live: false,
    jsonOut: "",
  };
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--diting" && argv[i + 1]) opts.ditingBin = argv[++i];
    else if (argv[i] === "--chrome" && argv[i + 1]) opts.chromeBin = argv[++i];
    else if (argv[i] === "--lightpanda" && argv[i + 1]) opts.lightpandaBin = argv[++i];
    else if (argv[i] === "--cold-runs" && argv[i + 1]) opts.coldRuns = Math.max(1, Number(argv[++i]) || 3);
    else if (argv[i] === "--live") opts.live = true;
    else if (argv[i] === "--json-out" && argv[i + 1]) opts.jsonOut = argv[++i];
  }
  if (!opts.chromeBin) {
    for (const c of [
      "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
      "/usr/bin/google-chrome",
      "/usr/bin/chromium",
      "/usr/bin/chromium-browser",
    ]) {
      if (fs.existsSync(c)) {
        opts.chromeBin = c;
        break;
      }
    }
  }
  if (!opts.lightpandaBin) {
    opts.lightpandaBin = whichSync("lightpanda");
  }
  return opts;
}

function median(values) {
  if (!values.length) return 0;
  const s = [...values].sort((a, b) => a - b);
  const mid = Math.floor(s.length / 2);
  return s.length % 2 === 1 ? s[mid] : (s[mid - 1] + s[mid]) / 2;
}

function percentile(values, p) {
  if (!values.length) return 0;
  const s = [...values].sort((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.floor(s.length * p))];
}

function diskFootprintMb(binPath) {
  if (!binPath || !fs.existsSync(binPath)) return null;
  try {
    const real = fs.realpathSync(binPath);
    // On macOS, Google Chrome lives inside an .app bundle.
    const appIdx = real.indexOf(".app/");
    if (appIdx !== -1) {
      const appDir = real.slice(0, appIdx + 4);
      const out = execFileSync("du", ["-sk", appDir], { encoding: "utf8" }).trim();
      const kb = Number(out.split(/\s+/)[0]) || 0;
      return +(kb / 1024).toFixed(1);
    }
    return +(fs.statSync(real).size / (1024 * 1024)).toFixed(1);
  } catch {
    return null;
  }
}

function sampleProcessTreeRssKb(rootPid) {
  if (!rootPid) return 0;
  let directKb = 0;
  try {
    directKb = Number(
      execFileSync("ps", ["-o", "rss=", "-p", String(rootPid)], { encoding: "utf8" }).trim()
    ) || 0;
  } catch {
    directKb = 0;
  }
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
    const seen = new Set();
    while (queue.length) {
      const cur = queue.shift();
      if (seen.has(cur)) continue;
      seen.add(cur);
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

function cleanupProc(handle) {
  if (!handle) return;
  try {
    handle.proc?.kill("SIGTERM");
  } catch {}
  setTimeout(() => {
    try {
      handle.proc?.kill("SIGKILL");
    } catch {}
  }, 500).unref();
  if (handle.tmpDir) {
    try {
      fs.rmSync(handle.tmpDir, { recursive: true, force: true });
    } catch {}
  }
}

async function startDiting(bin) {
  const port = await allocatePort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const tmpDir = fs.mkdtempSync("/tmp/bench3-diting-");
  const t0 = performance.now();
  const proc = spawn(bin, [], {
    env: {
      ...process.env,
      DITING_BIND: `127.0.0.1:${port}`,
      DITING_ALLOW_PRIVATE_NETWORK: "1",
      DITING_NO_PLUGINS: "1",
      DITING_RESTORE_SESSIONS: "0",
      DITING_STORE: "0",
      DITING_CACHE_TTL_SECS: "0",
      DITING_COOKIE_STORE_DIR: tmpDir,
    },
    stdio: ["ignore", "ignore", "ignore"],
  });
  for (let i = 0; i < 200; i++) {
    try {
      const r = await fetch(`${baseUrl}/health`);
      if (r.ok) {
        const readyMs = performance.now() - t0;
        const h = await r.json();
        const verR = await fetch(`${baseUrl}/json/version`);
        const ver = await verR.json();
        const healthKb = h.rss_bytes ? Math.round(Number(h.rss_bytes) / 1024) : 0;
        const coldRssKb = Math.max(sampleProcessTreeRssKb(proc.pid), healthKb);
        return {
          name: "diting",
          version: `Diting v${h.version || "0.15.0"} (${h.commit || "local"})`,
          proc,
          pid: proc.pid,
          baseUrl,
          wsUrl: ver.webSocketDebuggerUrl,
          readyMs,
          coldRssKb,
          tmpDir,
        };
      }
    } catch {}
    await new Promise((r) => setTimeout(r, 15));
  }
  cleanupProc({ proc, tmpDir });
  throw new Error("Diting failed to start");
}

async function startChrome(bin) {
  const port = await allocatePort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const tmpDir = fs.mkdtempSync("/tmp/bench3-chrome-");
  const t0 = performance.now();
  const proc = spawn(
    bin,
    [
      "--headless=new",
      `--remote-debugging-port=${port}`,
      `--user-data-dir=${tmpDir}`,
      "--no-first-run",
      "--no-default-browser-check",
      "--disable-background-networking",
      "--disable-sync",
      "--disable-gpu",
      "--window-size=1280,800",
      "about:blank",
    ],
    { stdio: ["ignore", "ignore", "ignore"] }
  );
  for (let i = 0; i < 200; i++) {
    try {
      const r = await fetch(`${baseUrl}/json/version`);
      if (r.ok) {
        const readyMs = performance.now() - t0;
        const ver = await r.json();
        // Give helper renderer 150ms to finish spawning so cold RSS is honest
        await new Promise((r) => setTimeout(r, 150));
        const coldRssKb = sampleProcessTreeRssKb(proc.pid);
        return {
          name: "chrome",
          version: ver.Browser || "Headless Chrome",
          proc,
          pid: proc.pid,
          baseUrl,
          wsUrl: ver.webSocketDebuggerUrl,
          readyMs,
          coldRssKb,
          tmpDir,
        };
      }
    } catch {}
    await new Promise((r) => setTimeout(r, 20));
  }
  cleanupProc({ proc, tmpDir });
  throw new Error("Chrome failed to start");
}

async function startLightpanda(bin) {
  const port = await allocatePort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const t0 = performance.now();
  const proc = spawn(bin, ["serve", "--host", "127.0.0.1", "--port", String(port), "--log-level", "fatal"], {
    stdio: ["ignore", "ignore", "ignore"],
  });
  for (let i = 0; i < 200; i++) {
    try {
      const r = await fetch(`${baseUrl}/json/version`);
      if (r.ok) {
        const readyMs = performance.now() - t0;
        const ver = await r.json();
        const coldRssKb = sampleProcessTreeRssKb(proc.pid);
        return {
          name: "lightpanda",
          version: `Lightpanda ${ver["Lightpanda-Version"] || ver.Browser || "1.0"}`,
          proc,
          pid: proc.pid,
          baseUrl,
          wsUrl: ver.webSocketDebuggerUrl,
          readyMs,
          coldRssKb,
          tmpDir: null,
        };
      }
    } catch {}
    await new Promise((r) => setTimeout(r, 15));
  }
  cleanupProc({ proc });
  throw new Error("Lightpanda failed to start");
}

class CdpClient {
  constructor(wsUrl, { useBrowserContext = false } = {}) {
    this.wsUrl = wsUrl;
    this.useBrowserContext = useBrowserContext;
    this.ws = null;
    this.nextId = 1;
    this.pending = new Map();
    this.loadWaiters = new Map();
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
        if (msg.method === "Page.loadEventFired" && msg.sessionId) {
          const fn = this.loadWaiters.get(msg.sessionId);
          if (fn) {
            this.loadWaiters.delete(msg.sessionId);
            fn();
          }
        } else if (msg.method === "WebMCP.toolsAdded") {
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

  send(method, params = {}, sessionId = undefined, timeoutMs = 12000) {
    const id = this.nextId++;
    const payload = sessionId ? { id, method, params, sessionId } : { id, method, params };
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        if (this.pending.has(id)) {
          this.pending.delete(id);
          reject(new Error(`CDP timeout on ${method}`));
        }
      }, timeoutMs);
      this.pending.set(id, {
        resolve: (v) => {
          clearTimeout(timer);
          resolve(v);
        },
        reject: (e) => {
          clearTimeout(timer);
          reject(e);
        },
      });
      this.ws.send(JSON.stringify(payload));
    });
  }

  async newPage() {
    let browserContextId;
    if (this.useBrowserContext) {
      const ctx = await this.send("Target.createBrowserContext").catch(() => ({}));
      browserContextId = ctx.browserContextId;
    }
    const { targetId } = await this.send("Target.createTarget", {
      url: "about:blank",
      ...(browserContextId ? { browserContextId } : {}),
    });
    const { sessionId } = await this.send("Target.attachToTarget", { targetId, flatten: true });
    await this.send("Page.enable", {}, sessionId);
    await this.send("Runtime.enable", {}, sessionId);
    return { targetId, sessionId, browserContextId };
  }

  async closePage(page) {
    if (page?.targetId) {
      await this.send("Target.closeTarget", { targetId: page.targetId }).catch(() => {});
    }
    if (page?.browserContextId) {
      await this.send("Target.disposeBrowserContext", {
        browserContextId: page.browserContextId,
      }).catch(() => {});
    }
  }

  async navigateAndWait(sessionId, url, timeoutMs = 2500) {
    const loadPromise = new Promise((resolve) => {
      const t = setTimeout(() => {
        this.loadWaiters.delete(sessionId);
        resolve("timeout");
      }, timeoutMs);
      this.loadWaiters.set(sessionId, () => {
        clearTimeout(t);
        resolve("fired");
      });
    });
    await this.send("Page.navigate", { url }, sessionId, Math.max(12000, timeoutMs + 2000));
    // Diting settles synchronously on Page.navigate; Chrome & Lightpanda emit Page.loadEventFired.
    const quick = await this.evalVal(
      sessionId,
      `location.href !== 'about:blank' && document.readyState === 'complete'`
    ).catch(() => false);
    if (!quick) {
      await loadPromise;
    } else {
      this.loadWaiters.delete(sessionId);
    }
    // Wait up to 400ms for hydration / DOM ready when needed
    for (let i = 0; i < 8; i++) {
      const ready = await this.evalVal(
        sessionId,
        `location.href !== 'about:blank' && document.readyState === 'complete' && document.body != null`
      ).catch(() => false);
      if (ready) break;
      await new Promise((r) => setTimeout(r, 50));
    }
  }

  async evalVal(sessionId, expression) {
    const res = await this.send(
      "Runtime.evaluate",
      { expression, returnByValue: true, awaitPromise: true },
      sessionId
    );
    if (res.exceptionDetails) {
      throw new Error(`Eval exception: ${res.exceptionDetails.text || JSON.stringify(res.exceptionDetails)}`);
    }
    return res.result?.value;
  }

  async observeTurn(sessionId) {
    let visionTokens = 0;
    try {
      const shot = await this.send("Page.captureScreenshot", { format: "png" }, sessionId, 5000);
      if (shot?.data) visionTokens = VISION_TOKENS_PER_SHOT;
    } catch {
      visionTokens = 0;
    }
    const domDump = await this.evalVal(
      sessionId,
      `JSON.stringify({
        url: location.href,
        title: document.title,
        text: document.body ? (document.body.innerText || document.body.textContent || '') : '',
        controls: Array.from(document.querySelectorAll('a,button,input,select,textarea,iframe')).map((el, i) => ({
          idx: i, tag: el.tagName.toLowerCase(), id: el.id || undefined, name: el.getAttribute('name') || undefined,
          type: el.getAttribute('type') || undefined, text: (el.innerText || el.value || el.textContent || '').slice(0, 80)
        }))
      })`
    );
    return {
      textTokens: tokOf(domDump),
      visionTokens,
      domDump: String(domDump || ""),
    };
  }

  close() {
    try {
      this.ws?.close();
    } catch {}
  }
}

async function postJson(baseUrl, route, body) {
  const resp = await fetch(`${baseUrl}${route}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  const text = await resp.text();
  if (!resp.ok) throw new Error(`POST ${route} HTTP ${resp.status}: ${text.slice(0, 180)}`);
  return JSON.parse(text);
}

async function getText(baseUrl, route) {
  const resp = await fetch(`${baseUrl}${route}`);
  const text = await resp.text();
  if (!resp.ok) throw new Error(`GET ${route} HTTP ${resp.status}: ${text.slice(0, 180)}`);
  return text;
}

function refOf(snap, id) {
  const el = (snap.elements || []).find((e) => e.id === id);
  if (!el) throw new Error(`Missing element #${id} in snapshot`);
  return el.ref;
}

function buildCdpTasks(wsUrl, siteUrl, clientOpts = {}) {
  const withPage = (fn) => async () => {
    const cdp = new CdpClient(wsUrl, clientOpts);
    await cdp.connect();
    let page = null;
    try {
      page = await cdp.newPage();
      return await fn(cdp, page.sessionId);
    } finally {
      await cdp.closePage(page);
      cdp.close();
    }
  };

  return [
    {
      id: "T01_static_doc_extract",
      run: withPage(async (cdp, sid) => {
        await cdp.navigateAndWait(sid, `${siteUrl}/docs/rate-limits`);
        const obs = await cdp.observeTurn(sid);
        const ok = obs.domDump.includes("4,800 requests/min") && obs.domDump.includes("RL-ENT-4800");
        return { ok, textTokens: obs.textTokens, visionTokens: obs.visionTokens };
      }),
    },
    {
      id: "T02_spa_hydrated_state",
      run: withPage(async (cdp, sid) => {
        await cdp.navigateAndWait(sid, `${siteUrl}/spa/releases`);
        const obs = await cdp.observeTurn(sid);
        const ok = obs.domDump.includes("v2.18.4-lts") && obs.domDump.includes("PROMOTE_PRODUCTION");
        return { ok, textTokens: obs.textTokens, visionTokens: obs.visionTokens };
      }),
    },
    {
      id: "T03_catalog_filter_pagination",
      run: withPage(async (cdp, sid) => {
        await cdp.navigateAndWait(sid, `${siteUrl}/catalog`);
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
          textTokens: obs1.textTokens + obs2.textTokens + obs3.textTokens,
          visionTokens: obs1.visionTokens + obs2.visionTokens + obs3.visionTokens,
        };
      }),
    },
    {
      id: "T04_auth_login_cookie_persist",
      run: withPage(async (cdp, sid) => {
        await cdp.navigateAndWait(sid, `${siteUrl}/auth/login`);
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
          textTokens: obs1.textTokens + obs2.textTokens,
          visionTokens: obs1.visionTokens + obs2.visionTokens,
        };
      }),
    },
    {
      id: "T05_flight_booking_form",
      run: withPage(async (cdp, sid) => {
        await cdp.navigateAndWait(sid, `${siteUrl}/travel/book`);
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
          textTokens: obs1.textTokens + obs2.textTokens,
          visionTokens: obs1.visionTokens + obs2.visionTokens,
        };
      }),
    },
    {
      id: "T06_xhr_ticket_net_watch",
      run: withPage(async (cdp, sid) => {
        await cdp.navigateAndWait(sid, `${siteUrl}/support/new`);
        const obs1 = await cdp.observeTurn(sid);
        await cdp.evalVal(
          sid,
          `(() => {
            document.querySelector('#subj').value = 'BGP Flap US-Central';
            document.querySelector('#sev').value = 'sev1';
            document.querySelector('#submit-ticket').click();
          })()`
        );
        await cdp.evalVal(sid, "new Promise(r => setTimeout(r, 80))");
        const obs2 = await cdp.observeTurn(sid);
        const ok = obs2.domDump.includes("TKT-") && obs2.domDump.includes("sev1");
        return {
          ok,
          textTokens: obs1.textTokens + obs2.textTokens,
          visionTokens: obs1.visionTokens + obs2.visionTokens,
        };
      }),
    },
    {
      id: "T07_iframe_subdoc_extract",
      run: withPage(async (cdp, sid) => {
        await cdp.navigateAndWait(sid, `${siteUrl}/checkout/parent`);
        const obs1 = await cdp.observeTurn(sid);
        const subText = await cdp.evalVal(
          sid,
          "(() => { const d = document.getElementById('duty-frame')?.contentDocument; return d && d.body ? (d.body.innerText || d.body.textContent || '') : ''; })()"
        );
        const obs2 = await cdp.observeTurn(sid);
        const ok = String(subText).includes("DUTY-HK-910");
        return {
          ok,
          textTokens: obs1.textTokens + obs2.textTokens + tokOf(subText),
          visionTokens: obs1.visionTokens + obs2.visionTokens,
        };
      }),
    },
    {
      id: "T08_ledger_80row_aggregation",
      run: withPage(async (cdp, sid) => {
        await cdp.navigateAndWait(sid, `${siteUrl}/finance/ledger`);
        const obs = await cdp.observeTurn(sid);
        const sum = await cdp.evalVal(
          sid,
          `Array.from(document.querySelectorAll("tr[data-status='OVERDUE']"))
             .reduce((a, tr) => a + Number(tr.getAttribute('data-amount')), 0)`
        );
        const ok = sum > 0 && obs.domDump.includes(`(${sum})`);
        return { ok, textTokens: obs.textTokens, visionTokens: obs.visionTokens };
      }),
    },
    {
      id: "T09_webmcp_typed_procurement",
      run: withPage(async (cdp, sid) => {
        await cdp.navigateAndWait(sid, `${siteUrl}/shop.html`);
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
          textTokens: obs1.textTokens + obs2.textTokens + obs3.textTokens,
          visionTokens: obs1.visionTokens + obs2.visionTokens + obs3.visionTokens,
        };
      }),
    },
    {
      id: "T10_flow_zero_token_replay",
      run: withPage(async (cdp, sid) => {
        await cdp.navigateAndWait(sid, `${siteUrl}/support/new`);
        const obs1 = await cdp.observeTurn(sid);
        await cdp.evalVal(
          sid,
          `(() => {
            document.querySelector('#subj').value = 'Automated Replay Escalation';
            document.querySelector('#sev').value = 'sev1';
            document.querySelector('#submit-ticket').click();
          })()`
        );
        await cdp.evalVal(sid, "new Promise(r => setTimeout(r, 80))");
        const obs2 = await cdp.observeTurn(sid);
        const ok = obs2.domDump.includes("TKT-");
        return {
          ok,
          textTokens: obs1.textTokens + obs2.textTokens,
          visionTokens: obs1.visionTokens + obs2.visionTokens,
        };
      }),
    },
  ];
}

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
        return { ok, textTokens: tokOf(md), visionTokens: 0 };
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
        return { ok, textTokens: tokOf(raw), visionTokens: 0 };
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
          await postJson(ditingUrl, `/session/${sid}/input`, { ref: refOf(snap, "region"), text: "eu-central" });
          await postJson(ditingUrl, `/session/${sid}/input`, { ref: refOf(snap, "min-ram"), text: "200" });
          await postJson(ditingUrl, `/session/${sid}/click`, { ref: refOf(snap, "apply-filter") });
          const nextRes = await postJson(ditingUrl, `/session/${sid}/click`, { ref: refOf(snap, "next-page") });
          const textAfter = String(nextRes.text_after || "");
          const ok = textAfter.includes("r7a.8xlarge-spot") && textAfter.includes("$0.79/hr");
          return { ok, textTokens: tokOf(snapRaw) + tokOf(textAfter), visionTokens: 0 };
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
          await postJson(ditingUrl, `/session/${sid}/input`, { ref: refOf(snap, "email"), text: "ops@acme.test" });
          await postJson(ditingUrl, `/session/${sid}/input`, { ref: refOf(snap, "password"), text: "s3cret-pass" });
          const loginRes = await postJson(ditingUrl, `/session/${sid}/click`, { ref: refOf(snap, "login-btn") });
          const textAfter = String(loginRes.text_after || "");
          const ok = textAfter.includes("INV-2026-8841") && textAfter.includes("$4,320.00");
          return { ok, textTokens: tokOf(snapRaw) + tokOf(textAfter), visionTokens: 0 };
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
          await postJson(ditingUrl, `/session/${sid}/input`, { ref: refOf(snap, "dest"), text: "NRT" });
          await postJson(ditingUrl, `/session/${sid}/input`, { ref: refOf(snap, "cabin"), text: "business" });
          await postJson(ditingUrl, `/session/${sid}/click`, { ref: refOf(snap, "bag") });
          const bookRes = await postJson(ditingUrl, `/session/${sid}/click`, { ref: refOf(snap, "book-btn") });
          const textAfter = String(bookRes.text_after || "");
          const ok = textAfter.includes("SFO-NRT-BUSINESS-BAG1") && textAfter.includes("#PNR7749");
          return { ok, textTokens: tokOf(snapRaw) + tokOf(textAfter), visionTokens: 0 };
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
          await postJson(ditingUrl, `/session/${sid}/input`, { ref: refOf(snap, "subj"), text: "BGP Flap US-Central" });
          await postJson(ditingUrl, `/session/${sid}/input`, { ref: refOf(snap, "sev"), text: "sev1" });
          await postJson(ditingUrl, `/session/${sid}/click`, { ref: refOf(snap, "submit-ticket") });
          const hitsRaw = await getText(ditingUrl, `/session/${sid}/net-watch/hits?drain=true`);
          const hits = JSON.parse(hitsRaw);
          const ok = hits.hits?.length === 1 && hits.hits[0].rule_id === "ticket_created";
          return { ok, textTokens: tokOf(snapRaw) + tokOf(hitsRaw), visionTokens: 0 };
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
        return { ok, textTokens: tokOf(txt), visionTokens: 0 };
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
          typeof r.js_extract_result === "string" ? JSON.parse(r.js_extract_result) : r.js_extract_result;
        const ok =
          parsed && parsed.overdueTotal > 0 && String(parsed.expected).includes(`(${parsed.overdueTotal})`);
        return { ok, textTokens: tokOf(raw), visionTokens: 0 };
      },
    },
    {
      id: "T09_webmcp_typed_procurement",
      async run() {
        const cdp = new CdpClient(wsUrl);
        await cdp.connect();
        let page = null;
        try {
          page = await cdp.newPage();
          await cdp.navigateAndWait(page.sessionId, `${siteUrl}/shop.html`);
          await cdp.send("WebMCP.enable", {}, page.sessionId);
          const tSearch = cdp.webmcpTools.get("search_inventory");
          const tOrder = cdp.webmcpTools.get("create_purchase_order");
          const invoke = async (tool, input) => {
            const { invocationId } = await cdp.send(
              "WebMCP.invokeTool",
              { frameId: tool.frameId || page.targetId, toolName: tool.name, input },
              page.sessionId
            );
            if (cdp.webmcpEarly.has(invocationId)) return cdp.webmcpEarly.get(invocationId);
            return await new Promise((r) => cdp.webmcpResponders.set(invocationId, r));
          };
          const res1 = await invoke(tSearch, { query: "H200", category: "gpu", in_stock_only: true });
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
          return { ok, textTokens: tokOf(schemaBytes + res1.output + res2.output), visionTokens: 0 };
        } finally {
          await cdp.closePage(page);
          cdp.close();
        }
      },
    },
    {
      id: "T10_flow_zero_token_replay",
      async run() {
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
        return { ok, textTokens: 0, visionTokens: 0 };
      },
    },
  ];
}

async function probeNativeWebMcp(wsUrl, siteUrl, clientOpts = {}) {
  const cdp = new CdpClient(wsUrl, clientOpts);
  await cdp.connect();
  let page = null;
  try {
    page = await cdp.newPage();
    await cdp.navigateAndWait(page.sessionId, `${siteUrl}/shop.html`);
    const jsSupport = await cdp.evalVal(
      page.sessionId,
      `JSON.stringify({
        navModelContext: typeof navigator.modelContext === 'object' && navigator.modelContext !== null,
        docModelContext: typeof document.modelContext === 'object' && document.modelContext !== null,
        hasRegisterTool: typeof (navigator.modelContext?.registerTool || document.modelContext?.registerTool) === 'function'
      })`
    );
    let cdpEnabled = false;
    try {
      await cdp.send("WebMCP.enable", {}, page.sessionId, 2000);
      await new Promise((r) => setTimeout(r, 80));
      cdpEnabled = true;
    } catch {
      cdpEnabled = false;
    }
    return {
      js: JSON.parse(jsSupport || "{}"),
      cdpEnabled,
      discoveredTools: [...cdp.webmcpTools.keys()],
    };
  } finally {
    await cdp.closePage(page);
    cdp.close();
  }
}

async function runSuite(label, tasks, pid, coldRssKb, ditingHealthUrl = null) {
  let peakRssKb = coldRssKb;
  const rows = [];
  const tStart = performance.now();
  for (const task of tasks) {
    const t0 = performance.now();
    let res;
    try {
      res = await task.run();
    } catch (e) {
      res = { ok: false, textTokens: 0, visionTokens: 0, error: e.message || String(e) };
    }
    const ms = performance.now() - t0;
    let rss = sampleProcessTreeRssKb(pid);
    if (ditingHealthUrl) {
      try {
        const h = await (await fetch(`${ditingHealthUrl}/health`)).json();
        if (h.rss_bytes) rss = Math.max(rss, Math.round(Number(h.rss_bytes) / 1024));
      } catch {}
    }
    peakRssKb = Math.max(peakRssKb, rss);
    rows.push({
      id: task.id,
      ok: Boolean(res.ok),
      ms: +ms.toFixed(1),
      textTokens: res.textTokens || 0,
      visionTokens: res.visionTokens || 0,
      totalTokens: (res.textTokens || 0) + (res.visionTokens || 0),
      error: res.error || null,
    });
  }
  const totalMs = performance.now() - tStart;
  const passed = rows.filter((r) => r.ok).length;
  const lat = rows.map((r) => r.ms);
  return {
    label,
    passed,
    total: rows.length,
    p50Ms: +percentile(lat, 0.5).toFixed(1),
    p95Ms: +percentile(lat, 0.95).toFixed(1),
    totalMs: +totalMs.toFixed(1),
    coldRssMb: +(coldRssKb / 1024).toFixed(1),
    peakRssMb: +(peakRssKb / 1024).toFixed(1),
    textTokens: rows.reduce((a, r) => a + r.textTokens, 0),
    visionTokens: rows.reduce((a, r) => a + r.visionTokens, 0),
    totalTokens: rows.reduce((a, r) => a + r.totalTokens, 0),
    tasks: rows,
  };
}

async function measureColdStarts(starter, bin, runs) {
  const readySamples = [];
  const rssSamples = [];
  let version = "";
  for (let i = 0; i < runs; i++) {
    const h = await starter(bin);
    version = h.version;
    readySamples.push(h.readyMs);
    rssSamples.push(h.coldRssKb);
    cleanupProc(h);
    await new Promise((r) => setTimeout(r, 150));
  }
  return {
    version,
    diskMb: diskFootprintMb(bin),
    coldReadyMs: +median(readySamples).toFixed(1),
    coldRssMb: +(median(rssSamples) / 1024).toFixed(1),
  };
}

async function runLivePublicBench(engines, opts) {
  const results = {};

  // 1. Headless Chrome (CDP innerText)
  if (engines.chrome) {
    const h = await startChrome(opts.chromeBin);
    let peak = h.coldRssKb;
    const rows = [];
    const cdp = new CdpClient(h.wsUrl);
    await cdp.connect();
    try {
      for (const url of LIVE_URLS) {
        const page = await cdp.newPage();
        const t0 = performance.now();
        let ok = false, chars = 0, err = null;
        try {
          await cdp.navigateAndWait(page.sessionId, url, 15000);
          const txt = await cdp.evalVal(page.sessionId, "document.body ? (document.body.innerText || '') : ''");
          chars = String(txt || "").trim().length;
          ok = chars > 40;
        } catch (e) {
          err = e.message;
        }
        const ms = +(performance.now() - t0).toFixed(1);
        peak = Math.max(peak, sampleProcessTreeRssKb(h.pid));
        rows.push({ url, ok, ms, chars, err });
        await cdp.closePage(page);
      }
    } finally {
      cdp.close();
      cleanupProc(h);
    }
    const okMs = rows.filter((r) => r.ok).map((r) => r.ms);
    results.chrome = {
      passed: rows.filter((r) => r.ok).length,
      total: rows.length,
      p50Ms: +median(okMs).toFixed(1),
      peakRssMb: +(peak / 1024).toFixed(1),
      rows,
    };
  }

  // 2. Lightpanda (`fetch --dump markdown` cold CLI + warm CDP)
  if (engines.lightpanda) {
    const h = await startLightpanda(opts.lightpandaBin);
    let peak = h.coldRssKb;
    const rows = [];
    const cdp = new CdpClient(h.wsUrl, { useBrowserContext: true });
    await cdp.connect();
    try {
      for (const url of LIVE_URLS) {
        const page = await cdp.newPage();
        const t0 = performance.now();
        let ok = false, chars = 0, err = null;
        try {
          await cdp.navigateAndWait(page.sessionId, url, 15000);
          const txt = await cdp.evalVal(page.sessionId, "document.body ? (document.body.innerText || document.body.textContent || '') : ''");
          chars = String(txt || "").trim().length;
          ok = chars > 40;
        } catch (e) {
          err = e.message;
        }
        const ms = +(performance.now() - t0).toFixed(1);
        peak = Math.max(peak, sampleProcessTreeRssKb(h.pid));
        rows.push({ url, ok, ms, chars, err });
        await cdp.closePage(page);
      }
    } finally {
      cdp.close();
      cleanupProc(h);
    }
    const okMs = rows.filter((r) => r.ok).map((r) => r.ms);
    results.lightpanda = {
      passed: rows.filter((r) => r.ok).length,
      total: rows.length,
      p50Ms: +median(okMs).toFixed(1),
      peakRssMb: +(peak / 1024).toFixed(1),
      rows,
    };
  }

  // 3. Diting (`POST /fetch` auto-tier markdown)
  if (engines.diting) {
    const h = await startDiting(opts.ditingBin);
    let peak = h.coldRssKb;
    const rows = [];
    try {
      for (const url of LIVE_URLS) {
        const t0 = performance.now();
        let ok = false, chars = 0, err = null;
        try {
          const r = await postJson(h.baseUrl, "/fetch", { url });
          const txt = String(r.content || "");
          chars = txt.trim().length;
          ok = chars > 40;
        } catch (e) {
          err = e.message;
        }
        const ms = +(performance.now() - t0).toFixed(1);
        let rss = sampleProcessTreeRssKb(h.pid);
        try {
          const hh = await (await fetch(`${h.baseUrl}/health`)).json();
          if (hh.rss_bytes) rss = Math.max(rss, Math.round(Number(hh.rss_bytes) / 1024));
        } catch {}
        peak = Math.max(peak, rss);
        rows.push({ url, ok, ms, chars, err });
      }
    } finally {
      cleanupProc(h);
    }
    const okMs = rows.filter((r) => r.ok).map((r) => r.ms);
    results.diting = {
      passed: rows.filter((r) => r.ok).length,
      total: rows.length,
      p50Ms: +median(okMs).toFixed(1),
      peakRssMb: +(peak / 1024).toFixed(1),
      rows,
    };
  }

  return results;
}

async function main() {
  const opts = parseArgs();
  if (!fs.existsSync(opts.ditingBin)) {
    throw new Error(`Diting binary not found at ${opts.ditingBin}; pass --diting <path>`);
  }

  const hostInfo = {
    platform: `${os.platform()} ${os.arch()}`,
    cpu: os.cpus()?.[0]?.model || "unknown",
    ramGb: +(os.totalmem() / (1024 ** 3)).toFixed(0),
    node: process.version,
    timestamp: new Date().toISOString(),
  };

  console.error(`Host: ${hostInfo.platform} | ${hostInfo.cpu} | ${hostInfo.ramGb} GB RAM | Node ${hostInfo.node}`);
  console.error(`Binaries: diting=${opts.ditingBin} | chrome=${opts.chromeBin || "SKIP"} | lightpanda=${opts.lightpandaBin || "SKIP"}`);

  // Phase 1: Cold-start & footprint (3 fresh runs median)
  const cold = {};
  if (opts.chromeBin) cold.chrome = await measureColdStarts(startChrome, opts.chromeBin, opts.coldRuns);
  if (opts.lightpandaBin) cold.lightpanda = await measureColdStarts(startLightpanda, opts.lightpandaBin, opts.coldRuns);
  cold.diting = await measureColdStarts(startDiting, opts.ditingBin, opts.coldRuns);

  // Phase 2: 10-task deterministic local suite + WebMCP capability probe
  const fixture = await startAgentFixtureServer();
  const suites = [];
  const webmcp = {};

  try {
    if (opts.chromeBin) {
      const h = await startChrome(opts.chromeBin);
      try {
        webmcp.chrome = await probeNativeWebMcp(h.wsUrl, fixture.baseUrl);
        suites.push(
          await runSuite(
            `${h.version} (CDP Screenshot+DOM)`,
            buildCdpTasks(h.wsUrl, fixture.baseUrl),
            h.pid,
            h.coldRssKb
          )
        );
      } finally {
        cleanupProc(h);
      }
    }

    if (opts.lightpandaBin) {
      const h = await startLightpanda(opts.lightpandaBin);
      try {
        webmcp.lightpanda = await probeNativeWebMcp(h.wsUrl, fixture.baseUrl, { useBrowserContext: true });
        suites.push(
          await runSuite(
            `${h.version} (CDP Screenshot+DOM)`,
            buildCdpTasks(h.wsUrl, fixture.baseUrl, { useBrowserContext: true }),
            h.pid,
            h.coldRssKb
          )
        );
      } finally {
        cleanupProc(h);
      }
    }

    // Diting CDP baseline (fresh server)
    {
      const h = await startDiting(opts.ditingBin);
      try {
        webmcp.diting = await probeNativeWebMcp(h.wsUrl, fixture.baseUrl);
        suites.push(
          await runSuite(
            `${h.version} (CDP Screenshot+DOM)`,
            buildCdpTasks(h.wsUrl, fixture.baseUrl),
            h.pid,
            h.coldRssKb,
            h.baseUrl
          )
        );
      } finally {
        cleanupProc(h);
      }
    }

    // Diting Native Info Engine (fresh server)
    {
      const h = await startDiting(opts.ditingBin);
      try {
        suites.push(
          await runSuite(
            `${h.version} (Native Info Engine)`,
            buildDitingNativeTasks(h.baseUrl, h.wsUrl, fixture.baseUrl),
            h.pid,
            h.coldRssKb,
            h.baseUrl
          )
        );
      } finally {
        cleanupProc(h);
      }
    }
  } finally {
    await new Promise((r) => fixture.server.close(r));
  }

  // Phase 3: Optional live public-web fetch
  let live = null;
  if (opts.live) {
    live = await runLivePublicBench(
      { chrome: Boolean(opts.chromeBin), lightpanda: Boolean(opts.lightpandaBin), diting: true },
      opts
    );
  }

  const report = { host: hostInfo, cold, webmcp, suites, live };

  // Print clean Markdown summary
  console.log("# 3-Way Local Agent Benchmark: Chrome vs Lightpanda vs Diting\n");
  console.log(`- **Host**: ${hostInfo.platform}, ${hostInfo.cpu}, ${hostInfo.ramGb} GB RAM, Node ${hostInfo.node}`);
  console.log(`- **Measured**: ${hostInfo.timestamp}\n`);

  console.log("## 1. Disk Footprint & Cold-Start Ready (median of " + opts.coldRuns + " fresh spawns)\n");
  console.log("| Engine | Version | Disk Size | Cold Start to Ready | Cold RSS (Process Tree) | Native WebMCP (`modelContext` + CDP) |");
  console.log("| --- | --- | ---: | ---: | ---: | --- |");
  for (const key of ["chrome", "lightpanda", "diting"]) {
    if (!cold[key]) continue;
    const c = cold[key];
    const wm = webmcp[key];
    const wmStr = wm?.discoveredTools?.length
      ? `Yes (${wm.discoveredTools.length} tools: ${wm.discoveredTools.join(", ")})`
      : wm?.js?.hasRegisterTool
      ? "JS only"
      : "No (0 tools)";
    console.log(`| ${key} | ${c.version} | ${c.diskMb ?? "n/a"} MB | ${c.coldReadyMs} ms | ${c.coldRssMb} MB | ${wmStr} |`);
  }

  console.log("\n## 2. Deterministic 10-Task Offline Agent Suite (`fixtures_server.mjs`)\n");
  console.log("| Engine & Mode | Pass Rate | p50 Latency | Total Time | Cold / Peak RSS | LLM Context Tokens (Text + Vision) |");
  console.log("| --- | ---: | ---: | ---: | ---: | ---: |");
  for (const s of suites) {
    console.log(
      `| ${s.label} | ${s.passed}/${s.total} | ${s.p50Ms} ms | ${s.totalMs} ms | ${s.coldRssMb} / ${s.peakRssMb} MB | ${s.totalTokens.toLocaleString()} (${s.textTokens.toLocaleString()} + ${s.visionTokens.toLocaleString()}) |`
    );
  }

  console.log("\n### Per-Task Breakdown\n");
  console.log("| Task | " + suites.map((s) => s.label).join(" | ") + " |");
  console.log("| --- | " + suites.map(() => "---").join(" | ") + " |");
  for (let i = 0; i < suites[0].tasks.length; i++) {
    const tid = suites[0].tasks[i].id;
    const cells = suites.map((s) => {
      const t = s.tasks[i];
      return t.ok ? `PASS (${t.ms}ms, ${t.totalTokens} tok)` : `FAIL (${t.error ? t.error.slice(0, 42) : "assert"})`;
    });
    console.log(`| \`${tid}\` | ${cells.join(" | ")} |`);
  }

  if (live) {
    console.log("\n## 3. Live Public Web Fetch (6 Real Sites)\n");
    console.log("| Engine | Pages OK | p50 Latency | Peak RSS |");
    console.log("| --- | ---: | ---: | ---: |");
    for (const [k, v] of Object.entries(live)) {
      console.log(`| ${k} | ${v.passed}/${v.total} | ${v.p50Ms} ms | ${v.peakRssMb} MB |`);
    }
  }

  if (opts.jsonOut) {
    fs.mkdirSync(path.dirname(opts.jsonOut), { recursive: true });
    fs.writeFileSync(opts.jsonOut, JSON.stringify(report, null, 2));
    console.error(`\nWrote JSON report to ${opts.jsonOut}`);
  }
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
