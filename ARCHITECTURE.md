# Diting Architecture

> **Status: authoritative.** This file legislates the layering of the tracked
> codebase. A change that crosses one of these boundaries updates this file in
> the same commit or does not land. `docs/` is local scratch by repository
> policy, so the authoritative copy intentionally lives at the repository root.
>
> Basis: v0.12.0 audit, rewritten main at the post-migration workspace shape.

## 1. What Diting is

Diting is a server-side browser engine and agent-facing acquisition product:
pages are fetched, rendered, searched, watched, driven, and re-emitted as data
or artifacts without Chromium. The engine owns the browser implementation; the
product owns acquisition, interaction, authoring, accounts, and protocol
faces.

The product thesis remains:

> **The agent's eyes, hands, mouth, and stage — on an engine we own, behind
> explicit network/protocol doors.**

- **Eyes** — acquire: fetch, metasearch, download, cache, extraction.
- **Hands** — interact: sessions, flows, accounts/personas, input, observation.
- **Mouth** — author: screenshots, PDF, video, OOXML, markdown/docgen output.
- **Stage (Generative UI Runtime)** — render and run Agent-generated interactive
  HTML/CSS/JS (mini-apps, dashboards, forms, playable Canvas/Grid games) on
  Diting's own V8 + CSS + Layout + Paint engine without Chromium:
  offline-sandboxed, canonical `app_root` path-jailed, 50ms JS spin-killed,
  48MB heap-capped, dirty-rect/scroll-shift rasterized, and 0%-idle-CPU.
- **Foundation** — the engine: network, DOM, CSS, layout, paint, fonts, JS
  runtime, page orchestration.
- **Doors** — the protocol faces: HTTP REST (including Firecrawl v1/v2 and
  interactive preview `/ui`), the CDP websocket bridge, WebDriver Classic and
  WebDriver BiDi, MCP
  stdio, the UI compositor (`--ui-compositor`), interactive preview
  (`diting preview`), headless UI quality gate (`diting ui-check`), and the
  CLI/diagnostic entrypoints (`diting setup`, `diting doctor`).

## 1.1 Product strategy guardrail

The current owner-approved strategy (2026-12-25) is two layers.

The engine stays **engine-first, local/self-hosted, and single-binary**. The
browser binary serves local sessions only. It does not grow API-key checks,
balances, invoices, a hosted session fleet, a managed proxy business, or a
public flow marketplace. Heap protection and dormant restore stay in the
engine: a realm that hits the heap limit three times is dropped, and a process
restart registers leftover sessions as dormant shells instead of re-running
their pages.

A separate front door, outside the browser binary, is an approved product: a
paid cloud browser. Callers authenticate with an API key, and that key is the
billing account. Usage is prepaid. When a key's balance reaches zero, the door
kills that key's sessions immediately. Each key has a concurrency cap and a
memory cap; a create that would exceed either is refused. A bill sent after
the fact is not a control. Hosted-incident 10-14 is why the caps and the
prepaid kill exist: a public process OOM-looped because restart eager-revived
every leftover keepalive SPA, and one heavy SPA climbed to about 7GB RSS by
repeatedly surviving heap-limit cancellation. Charging without those caps does
not contain that failure. Managed residential proxies and a public catalog of
site-specific flows stay out of both layers.

Do not add this door, or a copy of Browserbase, Steel, Hyperbrowser, or
Lexmount, to the browser binary. Competitor watching still improves the
engine: correctness, performance, extraction, protocol compatibility, and
real-site reliability. Moli, Obscura, Lightpanda, and similar projects are
engine signals. Their hosted packaging is not a feature mandate for the
binary.

High-value site-specific flows are **private operational memory**, not public
content inventory. Publishing concrete site flows can invite countermeasures,
make the flows rot faster, and create an unwanted maintenance/anti-abuse
burden. The engine ships no site-specific business logic or signature chains.
The desired loop is instead:

```text
agent explores a site once
  → distills the successful path into a private flow
  → strips or references secrets rather than embedding them
  → validates replay
  → repairs the flow from structured failure receipts when the site drifts
  → reuses the flow with zero additional model exploration cost
```

Public documentation may teach the flow format and use generic examples, but
must not become a public catalog of high-value site-specific know-how. Flow
assets belong to the user or organization that generated them; optional
sharing must stay inside an explicit trust boundary.

**Local Generative UI / Agent-HTML rendering** fits squarely inside the
engine-first, local/self-hosted, single-binary strategy. Diting provides
strictly generic runtime primitives — an offline network sandbox, canonical
`app_root` path jail, tiered load/interaction watchdogs, per-surface V8 heap
caps, a dirty-rect/scroll-shift UI compositor, the headless `ui-check` gate,
interactive `preview` / HTTP `/ui`, and the generic tamper-proof
`window.__ditingHost` bridge plus caller-supplied `preload_js` — and ships zero
host-product-specific UI business logic.

“Best engine” is measured by outcomes, not by counting browser API names:

1. real-site success, especially authenticated heavy SPAs and Chinese web
   workflows;
2. navigation, session, iframe, form, upload, storage, and document-lifecycle
   correctness;
3. startup time, memory use, concurrency, and long-running stability;
4. acquisition quality: extraction, markdown, search merging, receipts, and
   provenance useful to agents;
5. agent operability: stable typed APIs, diagnosable failures, replayable
   private flows, and zero-token reuse;
6. local control of the engine: no Chromium dependency, no cloud control plane
   inside the binary, and user custody of credentials, sessions, and workflow
   assets on a self-hosted process. The paid door is optional and external; a
   self-hosted binary runs without it;
7. interactive Generative UI fidelity: safe, low-latency, clickable/playable
   rendering of Agent-generated HTML/CSS/JS (apps, dashboards, Canvas/Grid
   games) with strict sandbox, watchdog, heap cap, dirty-rect paint, and
   zero-idle-CPU event loops.

## 2. Dependency direction, crate map, and binding rules

The compile-time dependency direction is one-way:

```text
faces → product/acquisition → authoring → engine facade/page → engine crates
```

The workspace has three ownership classes.

### House product crates

- `diting-browser` — product binary, acquisition server, sessions, search,
  flows, accounts, protocol faces, panel integration.
- `diting_authoring` — document/render artifact cluster: page pump, video,
  OOXML, docgen.

### House engine crates

- `diting` — namespace facade over the engine crates. It is a compatibility
  and assembly facade, not a proof that consumers use only `Page`.
- `diting_env` — environment constants, Chrome target, route/policy tables.
- `diting_dom` — live engine DOM and selector integration.
- `diting_html2md` — iterative, read-only DOM-to-Markdown converter.
- `diting_imgcodec` — pure-Rust PNG/JPEG encoding and header-only image dimension sniffing.
- `diting_css` — CSS parsing/cascade/computed style.
- `diting_layout` — layout, paint, text, fonts, image/paint data.
- `diting_net` — browser-grade HTTP client surface, policies, cookies,
  callbacks, network failure typing, stealth client construction.
- `diting_js` — Web-platform runtime integration: ops, realm bootstrap, timers,
  fetch/XHR, DOM bindings, module loading, watchdog interaction.
- `diting_page` — page/browser context orchestration and the high-level `Page`.
- `diting_runtime` — owned pure V8 runtime substrate: isolate/vm loop, op
  settlement, promise table, snapshots, module machinery (zero DOM/CSS/WebIDL).
- `diting_webidl` — native Rust WebIDL bindings, DOM/CSSOM wrappers, Web APIs,
  and worker wire sitting above `diting_runtime`, `diting_dom`, and `diting_css`
  (pure Rust + single V8 archive; zero BoringSSL/C/tokio so `diting_js/build.rs`
  stays cross-compile safe).
- `diting_ops` — op macro support used by the runtime layer.

### Vendored crates

Vendored crates under `crates/` are upstream-derived dependencies maintained
under the rules in `crates/VENDORED.md`. They are not first-party architecture
debt merely because they are large or use upstream style. Do not refactor them
for line-count or style reasons without treating the upstream sync boundary.

### R1 — Downward only

Faces may call product logic. Product and authoring may call engine APIs.
Engine crates never name product, authoring, or face modules. Nothing outside
face assembly imports a face.

The protocol faces are:

- `crates/diting-browser/src/routers/`
- `crates/diting-browser/src/firecrawl_compat.rs`
- `crates/diting-browser/src/firecrawl_routes.rs`
- `crates/diting-browser/src/webdriver.rs` and `crates/diting-browser/src/webdriver/`
- `crates/diting-browser/src/bidi/` — native W3C WebDriver BiDi WebSocket protocol face
- `crates/diting-browser/src/mcp.rs`
- `crates/diting-browser/src/doctor_cli.rs`
- `crates/diting-browser/src/setup_cli.rs`
- `crates/diting-browser/src/ui_check_cli.rs` — headless UI quality gate (`diting ui-check`)
- `crates/diting-browser/src/ui_compositor/` — generic UI compositor & interactive preview face (`--ui-compositor`, `diting preview`, and HTTP `/ui`)
- `crates/diting-browser/src/cdp/`
- thin assembly in `crates/diting-browser/src/main.rs`

CDP is a deliberate, current product face. Any document or script claiming
that CDP was removed is stale.

### R2 — Engine purity

Engine crates must not depend on product web-framework or face dependencies
such as Axum, tower, product authoring formats, account/session logic, or the
product cross-check pipeline. Engine capabilities are consumed through typed
Rust APIs.

### R3 — Faces are thin and memory-safe

Faces own wire parsing, routing, parameter validation, protocol state, and
translation into typed product/session commands. Page behavior, browser
policy, and engine decisions move down. Face code carries no `unsafe`.

The CDP face may own protocol session/routing state because CDP session and
event ownership are themselves protocol concerns. It must not grow a second
browser engine or duplicate session business logic.

### R4 — One owner per runtime concern

A runtime concern has one owner. Examples already legislated by the audit:

- `diting_page::Page` owns document-start script groups.
- `diting_runtime` owns pure V8 loop/op-settlement/snapshot substrate semantics.
- `diting_webidl` owns native WebIDL interfaces and DOM/CSSOM wrappers above
  `diting_runtime`, `diting_dom`, and `diting_css`.
- `diting_js` owns web-platform runtime integration (ops, network/fetch/WS,
  realm bootstrap, watchdog) atop that substrate.
- Network policy belongs in `diting_net`, not in protocol faces.
- Authoring output ownership belongs in `diting_authoring`, not in acquisition
  route handlers.

### R5 — Contracts are typed

Values crossing layer boundaries are named types with documentation. Ad-hoc
JSON is allowed only at the outer wire edge and in deliberately dynamic flow
DSL positions; it is validated there and translated before crossing downward.
Handles that cross ownership boundaries must be opaque values with failure
semantics, not raw pointers that bypass Rust lifetimes.

### R6 — Features stay few and honest

The product feature gates are:

- `stealth` — compatibility no-op; the wire/BoringSSL stack is always built.
  It exists so existing deploy/CI feature strings keep resolving.
- `screenshot` — layout/paint/image support for raster output.
- `authoring` — optional authoring cluster, enabled by default;
  `--no-default-features` is intended to produce the acquisition-only face.

Every feature combination documented as supported must have at least a
compile-level CI check. A no-op feature must say so in the manifest. Optional
dependencies belong to the feature that actually uses them.

## 3. Engine API levels

The engine facade exposes more than `Page` by design. There are three explicit
API levels:

1. **Page/runtime API** — high-level page navigation, evaluation, events.
2. **Acquisition/render API** — network clients/policies and layout/paint
   primitives required by the acquisition and authoring product.
3. **Internal engine API** — implementation details that are exported today
   because the workspace split is younger than the call graph.

Level 3 is tolerated legacy surface, not the desired end state. New product
code should prefer levels 1 and 2. Moving an internal API into product use is
an architecture change and requires updating this file.

## 4. Product decomposition and ownership

### D4 — Authoring cluster

`diting_authoring` owns the mouth-side artifact pipeline: deterministic docgen
HTML, page PDF/PNG/JPEG pumping, timeline video, OOXML, and native PPTX. Its
`screenshot` feature owns the rendering pieces that need engine layout/paint;
docgen is pure text and does not.

### DOM and query boundaries

There are two deliberately separate DOM lifetimes built on the same `diting_dom`
implementation (after retiring the parallel `ego-tree` `htmlq` parser):

1. the live engine DOM in `diting_dom`, connected to layout, JS, mutation,
   and page lifetime;
2. inert, detached static `DomTree` snapshots parsed via product `dom_query`,
   used for search/extraction over already-downloaded HTML.

They never share node identity, JS wrappers, or live page state. Selector
behavior and parsing share one implementation (`diting_dom`), while tree
lifetimes stay strictly isolated.

### Product module splits

Large product modules split by responsibility, not by mechanical line count:
session actor/state/interaction/record, acquisition routes, output routes,
search engines, CDP protocol domains, out-of-process plugin supervision. A
split must preserve behavior and make the owner easier to name; it must not
scatter one algorithm across files just to satisfy a metric.

### D5 — Native single-binary core vs. out-of-process plugins

Diting's four product pillars — **Eyes** (`search/*` metasearch, `/fetch`,
`/v1/scrape`), **Hands** (`/session/*`, `/flow/run`, `account`, and generic
`diting_page::page::net_watch` rules), **Mouth** (`diting_authoring`:
`/render`, `/render_markdown`, `/pdf`, `/video`), and **Stage**
(`ui_compositor` covering `--ui-compositor`, `diting preview`, and HTTP `/ui`,
plus `ui_check_cli` / `diting ui-check`) — are native first-party
capabilities of the single `diting` binary. Do not split built-in search
engines, acquisition endpoints, panel/DRM integration, or `diting_authoring`
out into external plugin binaries.

The out-of-process plugin host (`crates/diting-browser/src/plugins/`,
specified in `PLUGIN_PROTOCOL.md`) exists strictly for **optional external or
private extensions** (such as custom enterprise search sources via additive
`search_providers`, or closed-source commercial integrations distributed
separately from the open-source repository). Built-in native search engine
names are protected from plugin shadowing, and built-in non-reserved HTTP
routes reject plugin wrapping unless `"override": true` is declared
explicitly.

## 5. Runtime, interaction, generated, and asset boundaries

Interaction truth is the live page at the moment an action runs. Cached or
previously observed geometry is advisory only; action-side re-checks belong
with the interaction implementation so a click is not dispatched into a dead,
moved, disabled, or occluded target merely because stale state once saw it.

Generated and external-data boundaries:

- Generated files are freshness-checked by `tools/webplatform/check_fresh.sh`.
- Large asset ownership is ratcheted by `scripts/check_assets.py`.
- Chrome font truth is external and pinned through the truth repository; the
  main repository carries the compressed runtime artifact and reproducibility
  metadata, not the raw measurement corpus.
- Checked-in WebIDL Rust truth tables (`crates/diting_webidl/src/webapi/*_gen.rs`)
  are generated from Chrome truth JSONs by `tools/webplatform/gen/gen_webidl_rust.py`
  and verified byte-for-byte by `tools/webplatform/check_fresh.sh`; they are
  exempt from the hand-written 1,500-line cap because their generator and
  inputs are governed directly.
- Linguist classification in `.gitattributes` is descriptive, never a way to
  hide ownership problems.

## 6. Size and complexity rule

### P1 — Production-line cap

The production-line cap for first-party files is 1,500 lines. Test-only items
and whole `tests.rs` files do not count. Generated WebIDL truth tables
(`*_gen.rs`) are exempt only when freshness-gated by `tools/webplatform/check_fresh.sh`.

### P2 — Responsibility-preserving splits

Files over cap must be split along responsibility boundaries. Do not split a
cohesive algorithm mechanically just to satisfy the number, and never raise a
grandfather count to make growth pass. If a rare file truly cannot be split
without behavior risk, it needs an explicit grandfather entry explaining the
behavioral constraint.

## 7. Verification contract

The local gate contract in `AGENTS.md` is binding. CI must run the same logic
or a stronger equivalent. A red CI job on main is a breakage, not noise.

Architectural audits are tripwires, not substitutes for type-system or runtime
verification. When they disagree with reality, the correct fix is to reconcile
this file, the audit, and the code — not to delete the signal.
