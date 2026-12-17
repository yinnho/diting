# Security Policy — Diting

Diting is a local, single-binary Rust + V8 information engine for AI agents
serving plain **HTTP REST**, **Firecrawl v1/v2 compatibility**, **CDP (Chrome
DevTools Protocol / Playwright)**, **native WebMCP** (enabled by default), and
a built-in **15-tool MCP JSON-RPC 2.0 stdio server (`diting mcp`)**, with lazy
multi-Isolate Web Workers and optional local plugins.

By design, Diting fetches and executes content from arbitrary, untrusted
origins. The trust boundary it must hold is: **page content is data, never
instructions** — for the engine, for the host process, and for the agent
consuming tool output.

## Supported versions

Security fixes land on `main` and ship in the next tagged release (current
release line: **`v0.16.x`**). Only the latest release line receives backports.

Ahead of `v0.15.0`, the engine completed **65 focused security and robustness
hardening rounds** covering V8/WebIDL recursion & sparse-iterator OOM bounds,
DOM/CSS/layout/SVG/table amplification bombs, `v8::Private` internal flag
sealing, post-DNS SSRF/loopback validation, CORS/CORP/SOP/CSP3/Trusted Types &
ServiceWorker origin isolation, CookieJar/HttpCache/storage boundaries,
CDP/WebDriver/Session/Plugin/HAR/Flow limits, and PDF/DOCX/PPTX/MP4 parser
safety.

## Reporting a vulnerability

Use GitHub private vulnerability reporting:
[Report a vulnerability](https://github.com/yinnho/diting/security/advisories/new).

Please do not open public issues for suspected vulnerabilities. We aim to
respond within 72 hours. A useful report includes:

- The binary version and commit (`diting --version` or `GET /health`)
- Feature flags it was built with (`GET /doctor`)
- A minimal reproducer (URL, HTML/JS fixture, or HTTP/CDP request pair)

## In-scope examples

- SSRF / private-network or loopback reachability from page-initiated requests
  (including post-DNS rebinding, redirects, WebSockets, and Workers)
- Sandbox escape or internal op/flag forgery via page JavaScript (main Isolate,
  dedicated Worker Isolates, dynamic import, or WebMCP tool invocation)
- Cross-origin data leaks across SOP, CORS, CORP, CSP3, Trusted Types,
  CookieJar, HttpCache, Storage, or ServiceWorker boundaries
- Credential handling leaks (seeded session cookies, `apiKey`, local plugin IPC)
- Prompt-injection payloads surviving the fetch/search sanitization layer
- Denial of service from untrusted page or document content (unbounded
  recursion/stack overflows, memory bombs, layout/table/SVG/archive amplification,
  unpreemptible Worker loops)

## Out of scope

- Anti-bot or fingerprint-detection mechanics that a site deliberately employs
  against automated access — we do not treat detection itself as a
  vulnerability, and we do not accept reports requesting CAPTCHA or access
  control bypasses.
- Vulnerabilities in third-party dependencies — report upstream; we track and
  upgrade via Dependabot.
