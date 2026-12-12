#!/usr/bin/env node
// Minimal zero-dependency Diting Plugin Protocol v1 example (Node.js 18+).
// Registers an additive `corp_kb` search provider merged into `GET /engines`
// and `POST /search`, plus a custom `GET /ext/kb/stats` route.

import http from "node:http";

const PLUGIN_ID = process.env.DITING_PLUGIN_ID || "corp-kb";
const BIND = process.env.DITING_PLUGIN_BIND || "127.0.0.1:0";
const PLUGIN_TOKEN = process.env.DITING_PLUGIN_TOKEN || "";

const sep = BIND.lastIndexOf(":");
const host = sep > 0 ? BIND.slice(0, sep) : "127.0.0.1";
const port = sep > 0 ? Number(BIND.slice(sep + 1)) : 0;

// Sample private knowledge-base records (replace with your internal SQL/ES/Vector DB).
const CORPUS = [
  {
    id: "ADR-005",
    title: "ADR-005: Single-Binary Core vs. Out-of-Process Plugin Boundary",
    url: "https://kb.internal.example/adr/005-single-binary-boundary",
    snippet:
      "Eyes (fetch/search/scrape), Hands (session/flow/net-watch), and Mouth (render/pdf/video) stay 100% native inside diting; plugins are strictly additive extensions.",
    tags: ["architecture", "plugin", "diting", "single-binary"],
  },
  {
    id: "RUN-104",
    title: "RUN-104: Zero-Token Private Flow Replay & Net-Watch Receipts",
    url: "https://kb.internal.example/runbooks/104-flow-replay-receipts",
    snippet:
      "Record authenticated multi-step browser flows once via /session/:id/export, arm net-watch rules, and replay deterministically via POST /flow/run.",
    tags: ["flow", "net-watch", "automation", "receipts"],
  },
  {
    id: "SEC-201",
    title: "SEC-201: Per-Launch Mutual Loopback Token Authentication",
    url: "https://kb.internal.example/security/201-plugin-tokens",
    snippet:
      "Diting injects 256-bit X-Diting-Plugin-Token and X-Diting-Host-Token secrets on every plugin spawn over 127.0.0.1.",
    tags: ["security", "token", "plugin", "loopback"],
  },
];

let queriesServed = 0;

function sendJson(res, status, payload) {
  const body = Buffer.from(JSON.stringify(payload), "utf8");
  res.writeHead(status, {
    "Content-Type": "application/json; charset=utf-8",
    "Content-Length": String(body.length),
  });
  res.end(body);
}

function readBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    req.on("error", reject);
  });
}

function authorized(req) {
  if (!PLUGIN_TOKEN) return false;
  return req.headers["x-diting-plugin-token"] === PLUGIN_TOKEN;
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url || "/", `http://${host}:${port}`);

  if (req.method === "GET" && url.pathname === "/_plugin/health") {
    return sendJson(res, 200, {
      ok: true,
      id: PLUGIN_ID,
      version: "0.1.0",
      protocol_version: 1,
    });
  }

  if (!authorized(req)) {
    return sendJson(res, 401, { error: "unauthorized" });
  }

  if (req.method === "POST" && url.pathname === "/_plugin/shutdown") {
    sendJson(res, 200, { ok: true });
    setImmediate(() => {
      server.close(() => process.exit(0));
    });
    return;
  }

  if (req.method === "GET" && url.pathname === "/ext/kb/stats") {
    return sendJson(res, 200, {
      plugin: PLUGIN_ID,
      documents: CORPUS.length,
      queries_served: queriesServed,
    });
  }

  if (req.method === "POST" && url.pathname === "/_plugin/search") {
    let payload = {};
    try {
      payload = JSON.parse((await readBody(req)) || "{}");
    } catch {
      return sendJson(res, 400, { error: "invalid_json" });
    }
    queriesServed += 1;
    const rawQuery = String(payload.query || "").trim().toLowerCase();
    const limit = Math.max(1, Math.min(Number(payload.limit || 10), 50));
    const terms = rawQuery.split(/\s+/).filter(Boolean);

    const scored = CORPUS.map((doc) => {
      const hay = `${doc.title} ${doc.snippet} ${doc.tags.join(" ")}`.toLowerCase();
      const score = terms.length === 0
        ? 1
        : terms.reduce((acc, t) => acc + (hay.includes(t) ? 1 : 0), 0);
      return { doc, score };
    })
      .filter((x) => x.score > 0)
      .sort((a, b) => b.score - a.score)
      .slice(0, limit);

    return sendJson(res, 200, {
      results: scored.map(({ doc, score }) => ({
        title: doc.title,
        url: doc.url,
        snippet: doc.snippet,
        extra: { doc_id: doc.id, matched_terms: score },
      })),
    });
  }

  return sendJson(res, 404, { error: "not_found", path: url.pathname });
});

server.listen(port, host);
