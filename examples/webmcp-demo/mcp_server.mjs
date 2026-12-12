#!/usr/bin/env node
// Zero-dependency MCP (Model Context Protocol) stdio bridge for Diting WebMCP.
// Connects to a running Diting instance over CDP (`DITING_URL`, default
// http://127.0.0.1:8089), attaches to a page (`WEBMCP_PAGE_URL`, optional),
// dynamically mirrors live page WebMCP tools (`tools/list`), and executes them
// via `WebMCP.invokeTool` (`tools/call`). Requires Node.js 22+ (built-in WebSocket).

import readline from "node:readline";

const DITING_URL = (process.env.DITING_URL || "http://127.0.0.1:8089").replace(/\/$/, "");
const INITIAL_URL = process.env.WEBMCP_PAGE_URL || "";

class CdpWebMcpBridge {
  constructor(baseUrl) {
    this.baseUrl = baseUrl;
    this.ws = null;
    this.nextId = 1;
    this.pending = new Map();
    this.responders = new Map();
    this.earlyResponses = new Map();
    this.sessionId = null;
    this.targetId = null;
    this.tools = new Map(); // name -> tool descriptor
    this.onToolsChanged = null;
  }

  async connect() {
    if (this.ws) return;
    const verResp = await fetch(`${this.baseUrl}/json/version`);
    if (!verResp.ok) {
      throw new Error(`Diting /json/version HTTP ${verResp.status}`);
    }
    const ver = await verResp.json();
    const wsUrl = ver.webSocketDebuggerUrl;
    if (!wsUrl) throw new Error("Missing webSocketDebuggerUrl");

    await new Promise((resolve, reject) => {
      const ws = new WebSocket(wsUrl);
      this.ws = ws;
      ws.addEventListener("open", () => resolve(), { once: true });
      ws.addEventListener("error", (err) => reject(err), { once: true });
      ws.addEventListener("message", (ev) => this.#onMessage(String(ev.data)));
    });

    const created = await this.send("Target.createTarget", { url: "about:blank" });
    this.targetId = created.targetId;
    const attached = await this.send("Target.attachToTarget", {
      targetId: this.targetId,
      flatten: true,
    });
    this.sessionId = attached.sessionId;
    await this.send("Page.enable", {}, this.sessionId);
    await this.send("WebMCP.enable", {}, this.sessionId);

    if (INITIAL_URL) {
      await this.navigate(INITIAL_URL);
    }
  }

  #onMessage(raw) {
    let msg;
    try {
      msg = JSON.parse(raw);
    } catch {
      return;
    }
    if (msg.id !== undefined && this.pending.has(msg.id)) {
      const { resolve, reject } = this.pending.get(msg.id);
      this.pending.delete(msg.id);
      if (msg.error) reject(new Error(msg.error.message || JSON.stringify(msg.error)));
      else resolve(msg.result || {});
      return;
    }
    if (msg.method === "WebMCP.toolsAdded") {
      let changed = false;
      for (const t of msg.params?.tools || []) {
        this.tools.set(t.name, t);
        changed = true;
      }
      if (changed && this.onToolsChanged) this.onToolsChanged();
    } else if (msg.method === "WebMCP.toolsRemoved") {
      let changed = false;
      for (const t of msg.params?.tools || []) {
        if (this.tools.delete(t.name)) changed = true;
      }
      if (changed && this.onToolsChanged) this.onToolsChanged();
    } else if (msg.method === "WebMCP.toolResponded") {
      const invId = msg.params?.invocationId;
      if (invId && this.responders.has(invId)) {
        const waiter = this.responders.get(invId);
        this.responders.delete(invId);
        waiter(msg.params);
      } else if (invId) {
        this.earlyResponses.set(invId, msg.params);
      }
    }
  }

  send(method, params = {}, sessionId = undefined) {
    const id = this.nextId++;
    const payload = { id, method, params };
    if (sessionId) payload.sessionId = sessionId;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify(payload));
    });
  }

  async navigate(url) {
    await this.connect();
    this.tools.clear();
    await this.send("Page.navigate", { url }, this.sessionId);
    // Allow microtasks / imperative registerTool promises to settle, then ensure replay.
    await this.send(
      "Runtime.evaluate",
      { expression: "new Promise(r => setTimeout(r, 20))", awaitPromise: true },
      this.sessionId
    );
    await this.send("WebMCP.disable", {}, this.sessionId);
    await this.send("WebMCP.enable", {}, this.sessionId);
    return Array.from(this.tools.values());
  }

  async invokePageTool(toolName, args) {
    await this.connect();
    const tool = this.tools.get(toolName);
    if (!tool) {
      throw new Error(`Unknown WebMCP tool '${toolName}'. Navigate to a WebMCP page first.`);
    }
    const frameId = tool.frameId || this.targetId;
    const { invocationId } = await this.send(
      "WebMCP.invokeTool",
      { frameId, toolName, input: args || {} },
      this.sessionId
    );
    let outcome;
    if (this.earlyResponses.has(invocationId)) {
      outcome = this.earlyResponses.get(invocationId);
      this.earlyResponses.delete(invocationId);
    } else {
      outcome = await new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
          this.responders.delete(invocationId);
          reject(new Error(`WebMCP tool '${toolName}' timed out`));
        }, 15000);
        this.responders.set(invocationId, (p) => {
          clearTimeout(timer);
          resolve(p);
        });
      });
    }
    if (outcome.status !== "Completed") {
      throw new Error(outcome.errorText || `Tool ended with status ${outcome.status}`);
    }
    return outcome.output ?? "null";
  }

  async close() {
    if (!this.ws) return;
    try {
      if (this.targetId) {
        await this.send("Target.closeTarget", { targetId: this.targetId });
      }
    } catch {
      // ignore teardown errors
    }
    this.ws.close();
    this.ws = null;
  }
}

const bridge = new CdpWebMcpBridge(DITING_URL);

function writeRpc(msg) {
  process.stdout.write(`${JSON.stringify(msg)}\n`);
}

bridge.onToolsChanged = () => {
  writeRpc({ jsonrpc: "2.0", method: "notifications/tools/list_changed" });
};

function buildToolList() {
  const list = [
    {
      name: "webmcp_navigate",
      description:
        "Navigate Diting to a URL and discover all declarative (<form toolname>) and imperative (document.modelContext) WebMCP tools on the page.",
      inputSchema: {
        type: "object",
        required: ["url"],
        properties: {
          url: { type: "string", description: "Target HTTP/HTTPS URL to open in Diting" },
        },
      },
    },
  ];
  for (const t of bridge.tools.values()) {
    list.push({
      name: t.name,
      description: t.description || t.title || `WebMCP page tool ${t.name}`,
      inputSchema: t.inputSchema || { type: "object", properties: {} },
    });
  }
  return list;
}

async function handleRpc(req) {
  const { id, method, params } = req;
  if (method === "initialize") {
    await bridge.connect();
    return writeRpc({
      jsonrpc: "2.0",
      id,
      result: {
        protocolVersion: "2024-11-05",
        serverInfo: { name: "diting-webmcp-bridge", version: "0.14.0" },
        capabilities: { tools: { listChanged: true } },
      },
    });
  }
  if (method === "notifications/initialized") {
    return;
  }
  if (method === "tools/list") {
    await bridge.connect();
    return writeRpc({
      jsonrpc: "2.0",
      id,
      result: { tools: buildToolList() },
    });
  }
  if (method === "tools/call") {
    const name = params?.name;
    const args = params?.arguments || {};
    if (name === "webmcp_navigate") {
      const discovered = await bridge.navigate(String(args.url || ""));
      return writeRpc({
        jsonrpc: "2.0",
        id,
        result: {
          content: [
            {
              type: "text",
              text: JSON.stringify({
                navigated: args.url,
                discovered_tools: discovered.map((t) => ({
                  name: t.name,
                  description: t.description,
                  inputSchema: t.inputSchema,
                })),
              }),
            },
          ],
        },
      });
    }
    const outText = await bridge.invokePageTool(name, args);
    return writeRpc({
      jsonrpc: "2.0",
      id,
      result: {
        content: [{ type: "text", text: String(outText) }],
      },
    });
  }
  if (method === "ping") {
    return writeRpc({ jsonrpc: "2.0", id, result: {} });
  }
  if (id !== undefined) {
    return writeRpc({
      jsonrpc: "2.0",
      id,
      error: { code: -32601, message: `Method not found: ${method}` },
    });
  }
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", async (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let req;
  try {
    req = JSON.parse(trimmed);
  } catch {
    return;
  }
  try {
    await handleRpc(req);
  } catch (err) {
    if (req?.id !== undefined) {
      writeRpc({
        jsonrpc: "2.0",
        id: req.id,
        result: {
          isError: true,
          content: [{ type: "text", text: String(err?.message || err) }],
        },
      });
    }
  }
});

rl.on("close", async () => {
  await bridge.close();
  process.exit(0);
});
