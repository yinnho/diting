// Deterministic local HTTP fixture corpus for Diting Agent E2E Benchmark.
// Models 10 representative multi-step Online-Mind2Web / enterprise agent scenarios
// (static docs, hydrated SPA, catalog filter+pagination, cookie-auth dashboard,
// multi-control booking form, async XHR ticket + net-watch, embedded iframe widget,
// 80-row financial table, WebMCP procurement, and 0-token replayable flow).

import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const SHOP_HTML = fs.readFileSync(
  path.resolve(__dirname, "../../examples/webmcp-demo/shop.html"),
  "utf8"
);

const NAV_CHROME = `
  <style>
    body { margin: 0; font-family: system-ui, sans-serif; }
    label { display: block; margin-bottom: 10px; }
    button { margin-top: 6px; padding: 6px 12px; }
  </style>
  <header style="background:#0f172a;color:#fff;padding:12px 20px;">
    <strong>AcmeCloud Enterprise Portal</strong> · Docs · Pricing · Console · Support · Compliance · Status
  </header>
  <aside style="font-size:12px;color:#64748b;padding:8px 20px;background:#f8fafc;border-bottom:1px solid #e2e8f0;">
    Navigation: Overview | Quickstart | API v3 | SDKs (Rust, Python, TypeScript, Go) | SLA &amp; Security | Changelog 2026
  </aside>
`;

function parseCookies(req) {
  const out = {};
  const raw = req.headers.cookie || "";
  for (const part of raw.split(";")) {
    const idx = part.indexOf("=");
    if (idx > 0) {
      out[part.slice(0, idx).trim()] = part.slice(idx + 1).trim();
    }
  }
  return out;
}

function readBody(req) {
  return new Promise((resolve) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
  });
}

export async function startAgentFixtureServer() {
  let ticketSeq = 500;

  const server = http.createServer(async (req, res) => {
    const u = new URL(req.url || "/", "http://127.0.0.1");

    // T01: Static technical documentation article
    if (u.pathname === "/docs/rate-limits") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      return res.end(`<!doctype html><html><head><title>API v3 Rate Limits</title></head><body>
        ${NAV_CHROME}
        <main style="padding:20px;max-width:860px;">
          <h1>API v3 Rate Limits &amp; Retry Policy</h1>
          <p>All production workspaces use token-bucket enforcement at the edge gateway.</p>
          <h2>Tier Quotas</h2>
          <ul>
            <li>Starter Tier: 120 requests/min (burst 30)</li>
            <li>Enterprise Tier: 4,800 requests/min (burst 600)</li>
            <li>Dedicated Cluster: 25,000 requests/min (custom burst)</li>
          </ul>
          <p> Retry header: inspect <code>Retry-After-Ms</code> before backoff. SLA code: <strong>RL-ENT-4800</strong>.</p>
        </main>
      </body></html>`);
    }

    // T02: Client-rendered SPA with __INITIAL_STATE__ hydration
    if (u.pathname === "/spa/releases") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      return res.end(`<!doctype html><html><head><title>Release Telemetry SPA</title></head><body>
        ${NAV_CHROME}
        <div id="app">Loading telemetry bundle...</div>
        <script>
          window.__INITIAL_STATE__ = {
            currentRelease: "v2.18.4-lts",
            canaryErrorRatePct: 0.014,
            recommendedAction: "PROMOTE_PRODUCTION",
            regionsReady: ["us-central", "eu-west", "ap-east"]
          };
          const s = window.__INITIAL_STATE__;
          document.getElementById("app").innerHTML =
            "<h1>Release " + s.currentRelease + "</h1>" +
            "<p>Canary Error Rate: " + s.canaryErrorRatePct + "%</p>" +
            "<p data-decision='" + s.recommendedAction + "'>Verdict: " + s.recommendedAction + "</p>";
        </script>
      </body></html>`);
    }

    // T03: Multi-condition product catalog filter + pagination
    if (u.pathname === "/catalog") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      return res.end(`<!doctype html><html><head><title>Cloud Instance Catalog</title></head><body>
        ${NAV_CHROME}
        <main style="padding:20px;">
          <h1>Compute Instance Finder</h1>
          <label>Region
            <select id="region">
              <option value="us-east">us-east</option>
              <option value="eu-central">eu-central</option>
              <option value="ap-tokyo">ap-tokyo</option>
            </select>
          </label>
          <label>Min Memory GB <input id="min-ram" type="number" value="32"></label>
          <button id="apply-filter" type="button">Apply Filter</button>
          <button id="next-page" type="button">Page 2</button>
          <div id="results"></div>
        </main>
        <script>
          const ITEMS = [
            { id: "c7g.2xlarge", region: "eu-central", ram: 64, price: "$0.34/hr", page: 1 },
            { id: "r7i.4xlarge", region: "eu-central", ram: 128, price: "$1.08/hr", page: 1 },
            { id: "r7a.8xlarge-spot", region: "eu-central", ram: 256, price: "$0.79/hr", page: 2 },
            { id: "m7i.large", region: "us-east", ram: 8, price: "$0.10/hr", page: 1 }
          ];
          let curPage = 1;
          function render() {
            const reg = document.getElementById("region").value;
            const minRam = Number(document.getElementById("min-ram").value || 0);
            const rows = ITEMS.filter(x => x.region === reg && x.ram >= minRam && x.page === curPage);
            document.getElementById("results").innerHTML = rows.map(r =>
              "<div class='sku'><strong>" + r.id + "</strong> · " + r.ram + "GB · " + r.price + "</div>"
            ).join("") || "<p>No matches on page " + curPage + "</p>";
          }
          document.getElementById("apply-filter").addEventListener("click", () => { curPage = 1; render(); });
          document.getElementById("next-page").addEventListener("click", () => { curPage = 2; render(); });
          render();
        </script>
      </body></html>`);
    }

    // T04: Stateful login + cookie-gated billing dashboard
    if (u.pathname === "/auth/login" && req.method === "GET") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      return res.end(`<!doctype html><html><head><title>Sign In</title></head><body>
        ${NAV_CHROME}
        <form id="login-form" method="POST" action="/auth/login" style="padding:20px;">
          <h1>Workspace Sign In</h1>
          <label>Email <input id="email" name="email" type="email" required></label>
          <label>Password <input id="password" name="password" type="password" required></label>
          <button id="login-btn" type="submit">Sign In</button>
        </form>
      </body></html>`);
    }
    if (u.pathname === "/auth/login" && req.method === "POST") {
      const body = await readBody(req);
      const params = new URLSearchParams(body);
      if (params.get("email") === "ops@acme.test" && params.get("password") === "s3cret-pass") {
        res.writeHead(302, {
          "Set-Cookie": "acme_sid=verified_ops_2026; Path=/; HttpOnly",
          Location: "/auth/billing",
        });
        return res.end();
      }
      res.writeHead(401, { "Content-Type": "text/html; charset=utf-8" });
      return res.end("<html><body>Invalid credentials</body></html>");
    }
    if (u.pathname === "/auth/billing") {
      const cookies = parseCookies(req);
      if (cookies.acme_sid !== "verified_ops_2026") {
        res.writeHead(403, { "Content-Type": "text/html; charset=utf-8" });
        return res.end("<html><body>403 Unauthorized — login required</body></html>");
      }
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      return res.end(`<!doctype html><html><head><title>Billing Statements</title></head><body>
        ${NAV_CHROME}
        <main style="padding:20px;">
          <h1>December 2026 Invoice</h1>
          <p>Account: ops@acme.test</p>
          <p>Latest Invoice ID: <strong>INV-2026-8841</strong></p>
          <p>Balance Due: <strong>$4,320.00</strong></p>
        </main>
      </body></html>`);
    }

    // T05: Multi-control flight/travel reservation form
    if (u.pathname === "/travel/book") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      return res.end(`<!doctype html><html><head><title>Corporate Travel Desk</title></head><body>
        ${NAV_CHROME}
        <main style="padding:20px;">
          <h1>Book Corporate Flight</h1>
          <form id="flight-form">
            <label>Origin <input id="origin" value="SFO"></label>
            <label>Destination <input id="dest" placeholder="Airport code"></label>
            <label>Departure Date <input id="dep-date" type="date" value="2026-12-20"></label>
            <label>Cabin
              <select id="cabin">
                <option value="economy">Economy</option>
                <option value="business">Business</option>
              </select>
            </label>
            <label><input id="bag" type="checkbox"> Checked Equipment Case</label>
            <button id="book-btn" type="submit">Confirm Itinerary</button>
          </form>
          <div id="pnr-out"></div>
        </main>
        <script>
          document.getElementById("flight-form").addEventListener("submit", (e) => {
            e.preventDefault();
            const o = document.getElementById("origin").value.trim().toUpperCase();
            const d = document.getElementById("dest").value.trim().toUpperCase();
            const c = document.getElementById("cabin").value;
            const b = document.getElementById("bag").checked ? "BAG1" : "BAG0";
            document.getElementById("pnr-out").textContent =
              "PNR-CONFIRMED: " + o + "-" + d + "-" + c.toUpperCase() + "-" + b + " (#PNR7749)";
          });
        </script>
      </body></html>`);
    }

    // T06 & T10: Support ticket SPA firing async XHR/fetch POST (tests net-watch & flow replay)
    if (u.pathname === "/support/new") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      return res.end(`<!doctype html><html><head><title>Incident Escalation</title></head><body>
        ${NAV_CHROME}
        <main style="padding:20px;">
          <h1>Open Severity Ticket</h1>
          <form id="ticket-form">
            <label>Subject <input id="subj" required></label>
            <label>Severity
              <select id="sev">
                <option value="sev3">SEV-3</option>
                <option value="sev1">SEV-1</option>
              </select>
            </label>
            <button id="submit-ticket" type="submit">Dispatch Escalation</button>
          </form>
          <div id="ticket-status"></div>
        </main>
        <script>
          document.getElementById("ticket-form").addEventListener("submit", async (e) => {
            e.preventDefault();
            const resp = await fetch("/api/tickets/create", {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify({
                subject: document.getElementById("subj").value,
                severity: document.getElementById("sev").value
              })
            });
            const data = await resp.json();
            document.getElementById("ticket-status").textContent =
              "Created " + data.ticket_id + " (" + data.severity + ")";
          });
        </script>
      </body></html>`);
    }
    if (u.pathname === "/api/tickets/create" && req.method === "POST") {
      const payload = JSON.parse((await readBody(req)) || "{}");
      const id = `TKT-${++ticketSeq}`;
      res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
      return res.end(
        JSON.stringify({
          ok: true,
          ticket_id: id,
          severity: payload.severity || "sev3",
          subject: payload.subject || "",
        })
      );
    }

    // T07: Embedded iframe shipping/tariff calculator
    if (u.pathname === "/checkout/parent") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      return res.end(`<!doctype html><html><head><title>Order Summary</title></head><body>
        ${NAV_CHROME}
        <main style="padding:20px;">
          <h1>Customs &amp; Duty Estimator</h1>
          <iframe id="duty-frame" src="/checkout/widget" width="600" height="220"></iframe>
        </main>
      </body></html>`);
    }
    if (u.pathname === "/checkout/widget") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      return res.end(`<!doctype html><html><body>
        <div id="quote">Duty Quote Code: <strong>DUTY-HK-910</strong> · Estimated Tariff: $185.00</div>
      </body></html>`);
    }

    // T08: 80-row financial ledger table
    if (u.pathname === "/finance/ledger") {
      const rowsHtml = [];
      let expectedOverdueSum = 0;
      for (let i = 1; i <= 80; i++) {
        const amount = (i * 137) % 900 + 100;
        const status = i % 11 === 0 ? "OVERDUE" : "PAID";
        if (status === "OVERDUE") expectedOverdueSum += amount;
        rowsHtml.push(
          `<tr class="ledger-row" data-status="${status}" data-amount="${amount}">` +
            `<td>TX-${1000 + i}</td><td>Vendor-${(i % 9) + 1}</td><td>${status}</td><td>$${amount}</td></tr>`
        );
      }
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      return res.end(`<!doctype html><html><head><title>Q4 AP Ledger (${expectedOverdueSum})</title></head><body>
        ${NAV_CHROME}
        <main style="padding:20px;">
          <h1>Accounts Payable Ledger (80 Entries)</h1>
          <table id="ledger"><thead><tr><th>ID</th><th>Vendor</th><th>Status</th><th>USD</th></tr></thead>
          <tbody>${rowsHtml.join("")}</tbody></table>
        </main>
      </body></html>`);
    }

    // T09: WebMCP dual-mode procurement portal
    if (u.pathname === "/shop.html") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      return res.end(SHOP_HTML);
    }

    res.writeHead(404, { "Content-Type": "text/plain" });
    res.end("Not found");
  });

  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  const { port } = server.address();
  return { server, baseUrl: `http://127.0.0.1:${port}` };
}
