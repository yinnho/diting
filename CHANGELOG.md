# Changelog

Detailed release engineering history for **Diting**. For current conformance and benchmark baselines, see [`CONFORMANCE.md`](CONFORMANCE.md), [`BENCHMARKS.md`](BENCHMARKS.md), and [`tools/diting-wpt-runner/SCORECARD.md`](tools/diting-wpt-runner/SCORECARD.md).

---

## v0.23.0 — Speedometer 3.1 `40.15` (Overtakes Chrome 159 on `13/20` Suites), `94.59%` WPT Tier-A (`+5`, Zero Regressions), Native GPU WebGL2 3D & 48 kHz Web Audio *(Final `0.x` V8-Era Milestone)*

> **Release Milestone**: `v0.23.0` seals the `0.x` Rust + V8 era of Diting (`98` commits over `v0.22.0`, Waves 1–26), lifting Speedometer 3.1 **`13.2×`** (`3.05 → 40.15` PGO / `35.61` plain release) past Chrome 159 while raising 47-suite official upstream WPT Tier-A to **`94.59%`** with zero deterministic regressions and adding native GPU WebGL2 3D, multi-touch, and 48 kHz Web Audio. Future `1.0.0` engineering shifts to Diting's own next-generation Rust JavaScript engine.

- **Speedometer 3.1 (`40.15` 10-iter PGO mean / `41.20` steady / `41.81` peak; `35.61` plain non-PGO release) — Overtakes Chrome 159 (`39.10`) on `13/20` Suites at `-60.8%` RAM**:
  - **PGO ThinLTO (10 iterations, Apple Silicon macOS)**: **`40.15`** mean, **`41.20`** steady (Iter 2–9), **`41.81`** peak (Run 2 Iter 1), **`25.02 ms`** geomean, **`606.3 MB`** end RSS (**`-60.8%`** vs. Chrome 159's `1,548.3 MB` peak RSS) — **`13.2×`** vs. `v0.22.0` (`3.05`) and **`27.5×`** vs. `v0.20.0` (`1.46`), with **9/9 BIT-EXACT** DOM+Canvas pixel parity.
  - **Plain non-PGO release (`cargo build --release`)**: **`35.61`** 10-iter mean, **`37.00`** peak, **`28.21 ms`** geomean, **`612.9 MB`** end RSS (`14.26s` wall).
  - **Beats Chrome 159 (`39.10` / `25.68 ms`) on `13/20` suites**: `Editor-TipTap` (`27.99` vs `49.44 ms`, **-43.4%**), `NewsSite-Next` (`37.50` vs `51.88 ms`, **-27.7%**), `NewsSite-Nuxt` (`36.39` vs `44.04 ms`, **-17.4%**), `React-Stockcharts-SVG` (`53.13` vs `60.36 ms`, **-12.0%**), `Charts-observable-plot` (`33.34` vs `36.46 ms`, **-8.6%**), `TodoMVC-Vue` (`14.65` vs `15.66 ms`, **-6.4%**), `TodoMVC-JavaScript-ES5` (`26.31` vs `28.06 ms`, **-6.2%**), `Editor-CodeMirror` (`20.09` vs `21.26 ms`, **-5.5%**), `TodoMVC-Svelte-Complex-DOM` (`8.21` vs `8.50 ms`, **-3.4%**), `TodoMVC-Preact-Complex-DOM` (`8.90` vs `9.18 ms`, **-3.1%**), `Charts-chartjs` (`34.33` vs `35.14 ms`, **-2.3%**), `TodoMVC-JavaScript-ES6-Webpack-Complex-DOM` (`25.14` vs `25.42 ms`, **-1.1%**), and `TodoMVC-jQuery` (`73.96` vs `74.24 ms`, **-0.4%**).
  - **Engine breakthroughs across Waves 1–25**: V8 Fast API expansion + zero-TLS `webidl_fast_cb!` / zero-`LookupIterator` WebIDL sweep, Blink-grounded shadow-scoped style/layout invalidation + contained-boundary incremental layout + OOF SimplifiedLayout, Complex-DOM selector fast plans & bucket sync + short-string pool, Oilpan-backed `EventTarget`/`Event`/`HcMeta` + zero-weak-callback `DomWrapperTable`, NEON SIMD HTML/Canvas2D + buffer-pool `innerHTML`, per-TreeScope `MutationObserver` isolation, and 1-hop same-origin iframe bindings.
- **Official Upstream WPT Tier-A `94.59%` (`9,676 / 10,229`, `+5` vs `v0.22.0`, `99.58%` Subtests, `9m 16s`) — Zero Regressions Across 98 Performance Commits**:
  - Cleared all **33/33** deterministic post-`v0.22.0` regressions while landing **+7** new passes (`dom` `+4` to `745/832 = 89.5%`, `xhr` `+1` to `441/445 = 99.1%`, `encoding` `+1` to `1,305/1,313 = 99.4%`): non-`encoding` 46 suites rise to **`93.89%`** (`8,371 / 8,916`, subtests **`98.13%`**), `10` suites at `100.0%`, `36 ≥ 90%`, `43 ≥ 80%`, faster wall time (**`9m 16s` / `556.11s`** vs `9m 30s`).
  - Hardened cross-context `DomWrapperTable` template gating (`is_in_top_ctx`), subframe `scrollIntoView` ownerDocument resolution, fast HTML parser EOF attribute bounds (preventing uninitialized read UB on truncated fragments), SVG iframe CSP response-header retention, detached-iframe `BroadcastChannel` silent ignore (HTML §9.5), silent navigation XHR abort (HTML §7.4.6.4), non-handler own-property static `NodeList` (fixing tampered-length `indexOf` hangs), `:host`/`:host-context` inside `:has()`, `:focus-within` detach invalidation, `moveBefore` flattened inline cleanup, and namespaced `style` attribute isolation.
- **Native GPU WebGL2 3D, Multi-Touch, 48 kHz Web Audio & 60 FPS Interactive UI Compositor (Waves 23 & 26)**:
  - **Real GPU WebGL2 3D (`--features gpu`)**: GLSL ES 3.00 → WGSL compilation (`naga`), shader pipeline caching, and zero-copy 3D + transparent 2D HUD compositing (`moba-3d` Three.js scene `60.24 FPS`).
  - **Full Multi-Touch (`touch.id` `0..9`)**: end-to-end `ui_compositor` → DOM `PointerEvent.pointerId` and `TouchEvent.{touches,changedTouches}` dispatch for concurrent multi-finger controls.
  - **Real-Time 48 kHz Stereo Web Audio DSP Mixer**: native `AudioContext` connected to low-latency 48 kHz f32le 2ch 20ms PCM output (`memfd_spsc` zero-copy ring + `audio_block` fallback).
  - **Interactive Game-Loop Polish**: `KeyboardEvent.repeat` + unified modifiers bitmask (`1=Shift, 2=Ctrl, 4=Alt, 8=Meta`), 60 FPS rAF pacing, and per-frame CSS `transition: transform` interpolation.
- **Dependency Hygiene**: `417` `Cargo.lock` packages (`+4` `naga` GLSL ES 3.00 frontend crates: `pp-rs`, `termcolor`, `unicode-xid`, `winapi-util`; `0` runtime duplicates in default `stealth,screenshot` release binary; `138.4 MiB` / `145,153,408 bytes` `aarch64-apple-darwin`).

---

## v0.22.0 — W3C BiDi #1 Globally (`97.6%`), WebMainBench `81.82`, Speedometer 3.1 `3.05`, BoringSSL (`413` Crates)

- **W3C WebDriver BiDi `97.6%` (`5,539 / 5,674`, `+4.6 pp` / `+261` vs `v0.21.0`, `74/74` shards, `0` errors, `0` shard timeouts, `123.08s`, `WDSPEC_TIMEOUT=10` aligning with upstream `wpt.fyi` `# META: timeout=long`) — #1 Globally**: overtakes **Chrome 159 Stable (`96.0%`, `5,226/5,444`)**, **Firefox 162 Stable (`95.6%`, `5,220/5,461`)**, and **Safari 27.3 Stable (`0.0%`, `0/3,648`)** across all 9 domains (`errors` `2/2` 100.0%, `browser` `314/314` 100.0% across all 5 shards, `input` `735/736` 99.9%, `storage` `345/348` 99.1%, `script` `1,296/1,325` 97.8% [`add_preload_script` 123/125, `call_function` 598/601, `evaluate` 439/445], `browsing_context` `1,252/1,287` 97.3% [`print` 137/137 100%, `load` 19/19 100%, `dom_content_loaded` 12/12 100%, `navigation_committed` 25/25 100%, `navigation_failed` 14/14 100%, `navigate` 120/121 99.2%, `reload` 41/42 97.6%], `session` `127/132` 96.2% [`capabilities` 12/12 100%], `network` `1,379/1,437` 96.0% [`set_cache_behavior` 27/27 100%, `continue_response` 212/212 100%, `add_data_collector` 65/65 100%, `continue_with_auth` 45/45 100%], `log` `89/93` 95.7%; even under the stricter 6s cap excluding 7 upstream `# META: timeout=long` `reload/wait.py` tests, Diting scores `97.5%`).
- **WebMainBench 545-Page Live Browser + Official Scorer (`81.82` self-run, `545/545` = `100.0%` OK)**: climbs **`+6.54 pts`** over `v0.21.0` (`75.28`), **`+14.29 pts`** over independent WebStone `v0.18.2` (`67.53` #1), and **`+26.29 pts`** ahead of #2 Moli (`55.53`) — `text_edit 73.83`, `code_edit 92.31`, `table_edit 82.43`, `table_TEDS 72.72`, `formula_edit 87.80`, p50 `108.1 ms` *(local self-run; independent WebStone `v0.18.2` `67.53` #1 remains separately cited)*.
- **Speedometer 3.1 (`3.05`, `+22.5%` vs `v0.21.0` / `+108.9%` vs `v0.20.0` & `723.7 MB` Peak RSS)**: native V8 `ObjectTemplate` `HTMLCollection`/`NodeList`, bulk `innerHTML`/`DOMParser`, persistent iframe match index, and Taffy `calc()` drive 3-iteration Speedometer 3.1 from `2.49` (`47.6s`) to **`3.05`** (`37.55s`) while lowering Peak RSS to **`723.7 MB`** (**`-61.3%`** vs `v0.20.0`'s `1,868.9 MB`, less than half of headless Chrome's `1,548.3 MB` on the same Apple Silicon machine), slashing `TodoMVC-jQuery` by **`-31.0%`** (`1,117 → 771 ms`) and `TodoMVC-Lit-Complex-DOM` by **`-17.6%`** (`753 → 621 ms`).
- **BoringSSL Consolidation & Dependency Slimming (`413` crates, `-45` vs `v0.21.0`, `-75` vs `v0.20.0`)**: consolidates all WebCrypto & SRI operations onto **BoringSSL (`btls-sys`)**, retiring **19 direct RustCrypto crates** (`aes`, `aes-gcm`, `cbc`, `ctr`, `sha1/2/3`, `hmac`, `hkdf`, `pbkdf2`, `rsa`, `p256/384/521`, `ed25519-dalek`, `x25519-dalek`, `signature`, `pkcs8`, `ecdsa`) with **`WebCryptoAPI 338/338 (100.00%)`** verified on upstream WPT, **`0` runtime duplicate crates**, and a **`126.33 MiB`** (`132,466,000 bytes`, `aarch64-apple-darwin`, `--features stealth,screenshot`) single release binary.
- **Official Upstream WPT Tier-A `94.54%` (`9,671 / 10,229`, `10` suites at `100.0%`, `99.58%` subtests, `9m 30s`)**: `compression` returns to `38/38` (`100.0%`, `+1`), `resource-timing` rises to `159/169` (`94.1%`, `+1`), non-`encoding` 46 suites reach **`93.84%`** (`8,367 / 8,916`, subtests **`98.12%`**), and follow-up fix `22e718f2` clears the single `HTMLCollection-as-prototype.html` regression (`dom/collections/` verified `12/12 = 100%`, `60/60` subtests on final binary; unadjusted `9,671 / 10,229` kept verbatim matching [`wptreport-v0.22.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.22.0-tier-a-47-suites.json.gz)).

---

## v0.21.0 — `94.54%` WPT Tier-A (`+69`), `93.0%` BiDi (`74/74` Shards), WebMainBench `75.28`, Speedometer `+70.5%` & `-30` Crates

- **W3C WebDriver BiDi `93.0%` (`5,278 / 5,674`, `+4.8 pp` vs `v0.20.0`, `74/74` shards, `0` errors, `0` shard timeouts, `194.9s`)**: ships full popups, downloads (`browser.setDownloadBehavior 41/41`, `downloadWillBegin 8/8`, `downloadEnd 11/12`), `fromCache`, `input.fileDialogOpened` (`14/15`), screencast (`startScreencast 52/54`, `stopScreencast 7/7`), `historyUpdated` (`15/15`), `locateNodes` (`205/206`), `input.performActions` (`659/659`), and deadlock-free `navigationStarted` (`27/29`) / `navigationFailed` (`12/14`) across all 9 domains.
- **Official Upstream WPT Tier-A `94.54%` (`9,670 / 10,229`, `+69` vs `v0.20.0`, `99.58%` subtests, `9m 48s`)**: non-`encoding` 46 suites climb to **`93.83%`** (`8,366 / 8,916`, subtests **`98.13%`**), driven by HTML Sanitizer / streaming HTML parsing, `<selectedcontent>`, ARIA reflection, `v8::Private` `dataset`, CSP3 DCL sweep, Fetch, and ResourceTiming (`html/dom +15`, `domparsing +14`, `dom +11`, `forms +10`, `interactive-elements +7`, `CSP +4`, `fetch/api +4`, `resource-timing +4`). Downloadable report: [`wptreport-v0.21.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.21.0-tier-a-47-suites.json.gz).
- **WebMainBench 545-Page Self-Run (`75.28`, `545/545` = `100.0%` OK)**: principled main-content extraction, table fallback, and pre-JS rescue lift overall score **`+7.75`** over independent `v0.18.2` (`67.53` #1) — `text_edit 71.85`, `code_edit 91.94`, `table_edit 70.70`, `table_TEDS 54.11`, `formula_edit 87.82`, p50 `103.5 ms`.
- **Speedometer 3.1 (`2.49`, `+70.5%` score & `-60.0%` Peak RSS to `747.8 MB`)**: eliminates the iframe GC retention leak and gates non-main-doc named sync, `<selectedcontent>`, and shadow-script scans to `O(1)` fast paths (`1.46 → 2.49`, `1,868.9 MB → 747.8 MB`, `Editor-CodeMirror 10.05×`, `Perf-Dashboard 4.57×`).
- **Engine Hygiene, Dependency Slimming & Compositor Hardening**: removes **30 external crates from `Cargo.lock` (`488 → 458`)** achieving `0` runtime multi-version duplicates; upgrades `axum 0.7 → 0.8` with a native ~100-line RFC 6455 WS upgrade on `tokio-tungstenite 0.30`; retires `deno_error` (100% `deno_*`-free), `unic-ucd-ident`, `urlencoding`, `futures`, and unused `tower-http/cors`; moves `8.84 MiB` macOS static blobs into `__TEXT,__const` (`__DATA_CONST -78.2%`); extracts static `mcp_tools.json` (`-110 KiB __text`); fixes CSP `<img onerror>` fork-bomb and CLI exit `atexit` race (`_exit`); and ships UI compositor `object-fit`/Flex `<img>` clipping, 48 MiB async media LRU cache, inline `<svg>` `currentColor`, and soft watchdog isolation.

---

## v0.20.0 — Native W3C WebDriver BiDi (`88.2%`), Stage B2 GPU (`14.56×`), WebMCP Draft Leadership & Zero-Server CLI

- **Native W3C WebDriver BiDi (`4,916+ / 5,573` = `88.2%` on official upstream WPT `webdriver/tests/bidi`)**: ships standalone `GET /session` and Classic `POST /session` (`webSocketUrl: true`) upgrade handoff on `:8089` across 8 BiDi domains with zero `unsafe`, per-context FIFO + fast-lane pause resolvers, child iframe resolution, `network.setExtraHeaders`, `network.*DataCollector`, `browser.{getClientWindows,setClientWindowState,setDownloadBehavior}`, full `RemoteValue`, CSP-safe `evaluate`/`callFunction`, and UAX #29 / PUA `input.performActions`.
- **Stage B2 Hardware GPU Pipeline (`--features gpu`) + Stage A+ Multi-Core CPU Tile Rasterizer**: `wgpu` Metal/Vulkan/GLES/DX12 backend with half-res large-sigma blur, single-submission multi-dirty-rect batching, persistent GPU surface, and GPU-resident Canvas 2D + lazy `Path2D` (**14.56×** glassmorphism `10.08 ms` / `100–111 FPS`, **4.91×** Canvas 2D `88 ms` / 10,320 shapes, `4.88 ms` multi-dirty-rect DOM game, `diff_px_gt8 = 0` parity); plus Stage A+ parallel tile rasterization and Pixel 5 real-device fixes (`95.4 ms → 31.0 ms`).
- **W3C WebMCP Draft Leadership (`82/83` standard `98.80%`, `103/116` w/ tentative)**: adds `ToolManager` (`window.toolManager`), `ToolSource` + `ToolSource.ready` (W3C PR `#440`), `Tool.prototype.execute()`, and `[Exposed=Window, SecureContext, Serializable] ToolExecutionError : DOMException` (`27/27`, cross-origin `10/10`, structured `27/27`, Worker `messageerror` isolation).
- **47-Suite Official Upstream WPT Tier-A (`93.86%+` in `9m 29s`, `-34.8%` faster)**: jumps to **`9,601+ / 10,229`** (`99.46%` subtests, `43/47` suites ≥ 80%) while cutting timeouts by **`-55.3%` (`123 → 55`)** and wall time from `14m 33s → 9m 29s` (`websockets +154` to `732/751`, `CSP +15` to `929/955`).
- **Zero-Server One-Shot CLI, `npx @yinnho/diting` & Generative UI**: adds zero-server CLI commands (`diting markdown|html|extract|screenshot|pdf|links|search|eval`), npm launcher `@yinnho/diting`, `diting ui-check` / `diting preview` / UDS+SHM UI compositor face, HTML5 mouse drag-and-drop, and live WebSocket dirty-rect takeover.

---

## v0.19.0 — Rust 1.101.0 + Edition 2024 + V8 15.8 (Chrome 158), `92.40%` WPT Tier-A & 5.25× SPA Speedup

- Upgrades all 15 house crates to **Rust 1.101.0** / **Edition 2024** / Cargo `resolver = "3"` with reproducible `trim-paths = "object"` builds and upgrades embedded JS to **`rusty_v8 158.1.0`** (**V8 `15.8.62.23` / Chrome 158**).
- Lands Rust 1.101 performance waves pushing **Tailwind 4K** `570.6 ms → 108.7 ms` (**5.25×**), **`dispatchEvent` 5K** `192.63 ms → 19.25 ms` (**10.0×**), **`getComputedStyle` 1500** `39.75 ms → 15.75 ms` (**2.52×**), and **Reflow 5×** `108.4 ms → 67.5 ms` (**-37.7%**) with `77.0 ms` cold start and `11.3 ms` PNG screenshots.
- Advances 47-suite official upstream WPT Tier-A to **`9,394 / 10,167` (`92.40%`, `+445` vs `v0.18.4`, 0 regressions)** and **`99.43%`** subtests while cutting runtime **-21.9%** to **`14m 33s`**.
- Seals 4-realm isolated-world membrane invariants enforced by `scripts/gate_realm.py`; fixes iframe `setPointerCapture` coordinate mapping, `performance.timing`, WebGL2 `readPixels`/`toDataURL`, and Playwright non-blocking clicks & file-chooser drains (`books.toscrape.com` `11.9s timeout → 58–86 ms`; WebStone Headless L2 **181/181**, L1 `raw_cdp` **374/375**, Playwright **133/133**).

---

## v0.18.5 — 3-Layer CSSOM/SPA Overhaul (`-36%` to `-76%` Latency), `diting setup` CLI & `wptreport.json` Export

- Eliminates three quadratic/cubic stylesheet scans in the hot SPA path (`@font-face` cache `64 → 1024` with zero-copy `Cow` stripping; stylesheet-only `SheetPropsStamp` caching + native `LayoutStyleHost` fast paths for `@property` / `CSSTransition` / `offsetParent` / fixed-containing-block / smooth-scroll), cutting heavy SPA latency by **36%–76%** (`primevue.org/virtualscroller/` `45s timeout → 10.3–11.7s`, `videojs.com` `39.0s → 9.3s`, `vant` `34.6s → 11.0s`, `falabella` `39.2s → 15.3s`).
- Adds `diting setup <client>` (`--list` / `--dry-run` / `--print`) to configure `diting mcp` across 7 MCP clients in one command.
- Adds standard `wpt.fyi` / `wptrunner` `--wptreport` JSON export to `tools/diting-wpt-runner`.

---

## v0.18.4 — `88.02%` WPT Tier-A (`+486` Cases), Round 3 Full-Codebase Hardening (50/50 Waves Q–T) & SVG `<img>` Rasterization

- Jumps to **`8,949 / 10,167` (`88.02%`)** cases and **`99.33%`** subtests across 47 upstream WPT suites (`9` suites at 100%, `29 ≥ 90%`, `37 ≥ 80%`) while cutting runtime **-19.7%** (`23m12s → 18m38s`).
- Closes all **50/50** Round-3 security, UB, sandbox, isolation, and single-stack audit findings (11 P0 + 24 P1 + 15 P2), splits 10 hotspot files under 1,252 prod lines, and adds SVG/`data:` `<img>` rasterization.

---

## v0.18.3 — Large ES Module Graphs, CDN `Origin` CORS, `disable_css`/`wait_ms` & Iframe HTML Fidelity

- Lifts ES module in-flight cap (`64 → 1024`, semaphore-paced to 24), forwards document origin `initiator_override` on cross-origin CDN module fetches, scales `script_deadline_ms` adaptively, adds `disable_css` and `wait_ms` to `/fetch` and `diting_fetch` MCP (cutting LexBench Web Fetch v5.0.0 timeouts by 67% `12 → 4`), and adds escaped `srcdoc` + flattened fallback bodies in `format="html"`.

---

## v0.18.2 — Multi-Session `SharedIsolate` Isolation, 100× Faster CSSOM Custom-Property Enumeration & Flow Failover

- Caches `getComputedStyle()` custom-property key enumeration per DOM mutation epoch (`O(N²) → O(N)`, 104×–125× faster on `:root`-heavy SPAs).
- Eliminates cross-context `SharedIsolate` leakage across native WebIDL microtask checkpoints and isolate-wide `foreground::drain`.
- Runs `wait(predicate)` via host-compiled IIFE (unblocking strict-CSP sites like `x.com` and `youtube.com`) and wires `op: "http"` flow steps into `diting_net::hedge` dynamic proxy failover.
- Measured independently by WebStone maintainers as **#1 of 6 browsers on WebMainBench (`67.53`, `103 ms` p50)** and **#1 of 6 local configs on LexBench Web Fetch (`69.2%` Full / `83.3%` Main)**.

---

## v0.18.1 — Phase 12 WPT Breakthrough (`83.24%`) & Short-Page Main-Content Extraction

- Advances 47-suite official upstream WPT Tier-A to **`8,463 / 10,167` (`83.24%`, `+338` vs `v0.18.0`, `99.08%` subtests, `80.89%` non-`encoding`)** with strict XML fragment parsing, cross-realm `Proxy.revocable` / `EventTarget` / `NodeIterator` / `window.event`, unified `DomTree::effective_nonce`, and short-page landmark boilerplate pruning.

---

## v0.18.0 — Real Per-Iframe `v8::Context` Realms & Waves A–P Single-Stack Hardening

- Replaces `with(__scope)` hoisting with genuine per-iframe child `v8::Context` realms (isolated CSP, globals, automatic teardown).
- Completes 16-wave security, memory-safety, and single-stack consolidation (`GOD_FILE_GRANDFATHER` & `R1B_EXCEPTIONS` zeroed), strips bogus `.prototype` from 1,939 non-constructible WebIDL methods, aligns WAAPI `getComputedStyle().transform` `matrix(...)` & `cubic-bezier` bisection, and adds per-session 8 MiB `HttpCache`.

---

## v0.17.1 — Architecture Hardening Waves 1–3C, Native `BinaryHeap` Timers & Static `x86_64-unknown-linux-musl`

- Moves timers/macrotasks to a native Rust `BinaryHeap` kernel with `O(ready)` `OpDriver` and `Weak` detached DOM wrappers; isolates `SharedIsolate` zombie attribution, DNS, sync XHR, and cookie/storage partitions; caches CDP `node_dom.js`/`AX_JS` per realm; adds `structure_epoch` layout reuse; drains pending HTTP navigations around `/eval`; and ships a 100% static `x86_64-unknown-linux-musl` release binary.

---

## v0.17.0 — Native V8 Kernel Overhaul & 24/7 Multi-Session Hardening

- Un-inverts the engine into pure-V8 `diting_runtime` + native `diting_webidl` with InternalField DOM wrappers, `NativeArena<T>`, and `v8::Private` slots (retiring 56 JS glue blobs, 125 WeakMaps, and 104 JSON ops; cutting house `unsafe` `260 → 93`, 100% `SAFETY`-documented): `getComputedStyle` **12.99×**, `DOM 1500` **6.56×**, `TreeWalker` **5.40×**, `/state` **5.15×**, `XPath` **4.82×**, 3 real SPAs CPU `-53.5%` / wall `-46.4%`.

---

## v0.16.3 — `7.1 MB` Cold Footprint & `56.2 MB` for 10 Concurrent V8 Sessions

- Enables V8 pointer compression (`v8_enable_pointer_compression`), `mimalloc`, empty-pseudo & lazy-paint layout elision, single-thread watchdog scheduler, and `1 Isolate → N Contexts` pooling (`DITING_CONTEXTS_PER_ISOLATE=4` default / `8` high-density): **7.1 MB** cold physical footprint (`11.8 MB` RSS), **56.2 MB** for 10 concurrent V8 sessions (`+3.74 MB`/session), reclaiming back to **14.9–15.3 MB (-92.7%)** after close.

---

## v0.16.2 — Heavy SPA Stability, `wait_until` Navigation & Pure-Rust Video Metadata

- Eliminates `IntersectionObserver` microtask livelock and `var()` selector thrash on heavy SPAs (**3×–10× faster** on `bilibili.com`/`qq.com`/`163.com`/`zhihu.com`), adds `wait_until` (`domcontentloaded`/`load`/`networkidle`), unifies proxy env routing, types `/fetch` transport errors as HTTP `502`/`504`, and adds pure-Rust MP4/MOV/WebM container metadata parsing for `HTMLMediaElement`.
