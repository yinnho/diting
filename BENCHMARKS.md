# Benchmarks

Reproducible standards, extraction, speed, memory, token-efficiency, and hardware GPU 2D/3D measurements for **Diting** (`v0.23.0`, Rust 1.101.0 · Edition 2024 · V8 15.8 / Chrome 158 · BoringSSL · zero Chromium — sealed milestone of the `0.x` Rust + V8 era).

Every table explicitly distinguishes independent third-party runs from local self-runs. For detailed W3C WebDriver BiDi, WPT 47-suite, and Lexbench conformance breakdowns, see [`CONFORMANCE.md`](CONFORMANCE.md) and [`tools/diting-wpt-runner/SCORECARD.md`](tools/diting-wpt-runner/SCORECARD.md).

---

## 1. Web Fetch & Extraction (WebMainBench & LexBench Web Fetch)

### Independent Third-Party WebStone Runs (`v0.18.2`, Maintainer-Verified)

Measured independently by the [WebStone](https://webstone.lexmount.io/?track=webfetch) maintainers (`v0.18.2`):

| Benchmark | Diting (`v0.18.2`) | Moli `1.1.31` | Chromium `156` | Lightpanda `1.0.6` | Delta vs. #2 / Chromium |
| --- | ---: | ---: | ---: | ---: | ---: |
| **WebMainBench overall (545 frozen pages)** | **67.53** | 55.53 | 49.86 | 47.27 | **+12.00 vs. Moli · +17.67 vs. Chromium (#1)** |
| **WebMainBench p50 latency** | **103 ms** | 450 ms | 1,463 ms | 378 ms | **4.4× vs. Moli · 14.2× vs. Chromium** |
| **Formulas / Code / Text** | **86.70 / 91.13 / 60.33** | — | — | — | [`webstone-site#56`](https://github.com/lexmount/webstone-site/pull/56#issuecomment-7979093738) |
| **LexBench Web Fetch (532 live tasks)** | **69.2% Full / 83.3% Main** | — | — | — | **#1 of 6 local configs** ([`webstone#515`](https://github.com/lexmount/webstone/pull/515)) |

### `v0.22.0` Local Self-Run (Live Browser + Official WebMainBench Scorer, `use_llm=false`)

*Distinct from the independent `v0.18.2` maintainer run above; WebStone `v0.22.0` profile PR: [`lexmount/webstone#542`](https://github.com/lexmount/webstone/pull/542).*

| Version | OK / Total | Overall | `text_edit` | `code_edit` | `table_edit` | `table_TEDS` | `formula_edit` | p50 Latency |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Diting `v0.22.0` (self-run)** | **545 / 545 (100%)** | **81.82** | **73.83** | **92.31** | **82.43** | **72.72** | **87.80** | **108.1 ms** |
| Diting `v0.21.0` (self-run) | 545 / 545 (100%) | 75.28 | 71.85 | 91.94 | 70.70 | 54.11 | 87.82 | 103.5 ms |
| Diting `v0.18.2` (independent #1) | 545 / 545 | 67.53 | 60.33 | 91.13 | 55.79 | 43.70 | 86.70 | 103 ms |

---

## 2. Speedometer 3.1 (Apple Silicon macOS)

| Engine / Version | Score | Wall Time / Geomean | RSS | Notes |
| --- | ---: | ---: | ---: | --- |
| **Diting `v0.23.0` (PGO ThinLTO, 10 iters)** | **40.15** 10-iter mean (**41.20** steady Iter 2–9, **41.81** peak) | **25.02 ms** geomean | **606.3 MB** end RSS | **`13.2×`** vs. `v0.22.0`, **`27.5×`** vs. `v0.20.0`, **`-60.8%`** RSS vs. Chrome 159; **overtakes Chrome 159 (`39.10`) on `13/20` suites** with **9/9 BIT-EXACT** DOM+Canvas pixel parity (Waves 1–25: V8 Fast API + zero-TLS `webidl_fast_cb!`, Blink-grounded shadow-scoped style/layout invalidation, contained-boundary incremental layout, OOF SimplifiedLayout, Oilpan `EventTarget`/`Event`/`HcMeta`, Complex-DOM selector fast plans & bucket sync, NEON SIMD HTML/Canvas2D, per-TreeScope MO, 1-hop same-origin iframe bindings) |
| **Diting `v0.23.0` (plain release, 10 iters)** | **35.61** 10-iter mean (**37.00** peak) | **28.21 ms** geomean (`14.26 s` wall) | **612.9 MB** end RSS | Standard `cargo build --release -p diting-browser --features stealth,screenshot` (zero PGO, verified post-WPT-zero-regression on final `v0.23.0` binary) |
| Chrome 159 (same Apple Silicon host) | 39.10 | 25.68 ms geomean | 1,548.3 MB peak | Same Apple Silicon host reference (`38.03–39.10` across runs) |
| Diting `main` (Wave 8, 4 iters) | 20.28 best 4-iter (19.95 5-run mean, 20.41 peak) | 49.32 ms geomean (`9.13 s` wall) | 388–404 MB end RSS | Early milestone (`6.65×` vs. `v0.22.0`) |
| Diting `v0.22.0` (3 iters) | **3.05** | 37.55 s wall | 723.7 MB peak | `+22.5%` vs. `v0.21.0`, `+108.9%` vs. `v0.20.0` |
| Diting `v0.21.0` (3 iters) | 2.49 | 48.09 s wall | 747.8 MB peak | Eliminated iframe GC retention leak (`Editor-CodeMirror` 10.05×) |
| Diting `v0.20.0` (3 iters) | 1.46 | 83.64 s wall | 1,868.9 MB peak | Initial baseline |

**13 / 20 Suites Where Diting `v0.23.0` (PGO) Beats Chrome 159 (same Apple Silicon host):** `Editor-TipTap` (`27.99` vs `49.44 ms`, **-43.4%**), `NewsSite-Next` (`37.50` vs `51.88 ms`, **-27.7%**), `NewsSite-Nuxt` (`36.39` vs `44.04 ms`, **-17.4%**), `React-Stockcharts-SVG` (`53.13` vs `60.36 ms`, **-12.0%**), `Charts-observable-plot` (`33.34` vs `36.46 ms`, **-8.6%**), `TodoMVC-Vue` (`14.65` vs `15.66 ms`, **-6.4%**), `TodoMVC-JavaScript-ES5` (`26.31` vs `28.06 ms`, **-6.2%**), `Editor-CodeMirror` (`20.09` vs `21.26 ms`, **-5.5%**), `TodoMVC-Svelte-Complex-DOM` (`8.21` vs `8.50 ms`, **-3.4%**), `TodoMVC-Preact-Complex-DOM` (`8.90` vs `9.18 ms`, **-3.1%**), `Charts-chartjs` (`34.33` vs `35.14 ms`, **-2.3%**), `TodoMVC-JavaScript-ES6-Webpack-Complex-DOM` (`25.14` vs `25.42 ms`, **-1.1%**), `TodoMVC-jQuery` (`73.96` vs `74.24 ms`, **-0.4%**).

---

## 3. Memory Footprint & Multi-Tab Density

Measured on Apple Silicon (`vmmap` PhysFP / RSS, release binary, `DITING_EPHEMERAL=1`, V8 pointer compression + `mimalloc`, `DITING_CONTEXTS_PER_ISOLATE=4` default / `8` high-density):

| Scenario | Diting (`K=4` default) | Diting (`K=8` high-density) | Headless Chrome (typical) |
| --- | ---: | ---: | ---: |
| **Cold start (0 tabs)** | **7.2 MB PhysFP** (`11.9 MB` RSS, 12T) | **7.1 MB PhysFP** (`11.8 MB` RSS, 12T) | ~820 MB |
| **5 concurrent V8 tabs** | **42.9 MB** | **33.3 MB** | ~1.2+ GB |
| **10 concurrent V8 tabs** | **67.5 MB** (`117.9 MB` RSS, 20T) | **56.2 MB** (`104.6 MB` RSS, 19T) | ~1.8+ GB |
| **Marginal cost per V8 tab** | **+5.00 MB / tab** | **+3.74 MB / tab** | ~150–200 MB / tab |
| **After closing all 10 tabs** | **14.9 MB** (`-92.7%` reclaim) | **15.3 MB** (`-92.5%` reclaim) | — |
| **Heavy GitHub SPA (3,077 DOM nodes)** | **84.9 MB live → 23.7 MB closed** | **90.3 MB live → 22.8 MB closed** | ~400+ MB |

### Real-Web Heavy SPA Reclaim vs. Lightpanda `1.0.9` (`v0.16.3`, Sequential `open → load → close`)

*Same Apple Silicon host & network (`vmmap` PhysFP). Note: Lightpanda has no CSS/layout/paint/screenshot engine and supports 1 BrowserContext; Diting runs full CSS/layout/CPU-paint with multi-context isolation.*

| Real-Web Heavy SPA (`K=4`) | Diting Live / Time / DOM | Diting Closed PhysFP | Lightpanda `1.0.9` Live / Time / DOM | Lightpanda Closed PhysFP |
| --- | ---: | ---: | ---: | ---: |
| `github.com/yinnho/diting` | **84.9 MB** · 12.65s · 3,077 nodes | **23.7 MB** | 60.3 MB · 4.36s · 3,059 nodes | 38.7 MB |
| `bilibili.com` | **75.8 MB** · **2.78s** · **1,443 nodes** | **23.6 MB** | 63.5 MB · 10.12s (`3.6×` slower) · 624 nodes | 57.6 MB |
| `zhihu.com` | **117.6 MB** · **3.35s** · 236 nodes | **24.8 MB** | 94.4 MB · 5.80s (`1.7×` slower) · 229 nodes | 60.3 MB |
| `juejin.cn` | **81.2 MB** · **2.52s** · **605 nodes** | **25.0 MB** | 52.9 MB · 13.23s (`5.3×` slower) · 8 nodes (blank) | 51.1 MB |

*Set `DITING_CONTEXTS_PER_ISOLATE=1` for strict 1:1 Isolate-per-session isolation, or `8` for maximum multi-tab density. Idle CPU: **0.00%** with 0–1 idle sessions, **0.25%** with 5 idle sessions.*

---

## 4. DOM / CSS / Layout Microbenchmarks & Binary Hygiene

Apple Silicon release binary (`v0.19.0`–`v0.22.0`):

| Workload / Metric | Before | Current | Delta |
| --- | ---: | ---: | ---: |
| **Tailwind 4K style + layout** | 570.6 ms | **108.7 ms** | **5.25×** |
| **`dispatchEvent` 5,000 events** | 192.63 ms | **19.25 ms** | **10.0×** |
| **`getComputedStyle` 1,500 nodes** | 39.75 ms | **15.75 ms** | **2.52×** |
| **Reflow 5×** | 108.4 ms | **67.5 ms** | **-37.7%** |
| **Cold start / Static PNG screenshot (CPU)** | — | **77.0 ms / 11.3 ms** | Single binary |
| **Workspace `Cargo.lock` packages (`v0.23.0`)** | 488 (`v0.20.0`) | **417** (`0` runtime duplicates) | **-71 crates** vs. `v0.20.0` (`+4` `naga` GLSL ES 3.00 crates for WebGL2 3D; 19 RustCrypto retired → BoringSSL) |
| **Release binary size (`aarch64-apple-darwin`)** | — | **138.4 MiB** (`145,153,408 bytes`) | `--features stealth,screenshot` |

---

## 5. Hardware GPU 2D & Canvas 2D Rasterization (Stage B2, `--features gpu`)

Measured on **Apple M1 Pro (Metal)** at **1080p** (`1080×2252` / `1032×1832`) in release mode comparing Diting's multi-core CPU rasterizer (Stage A+) vs. Stage B1 vs. Stage B2 (`wgpu` Metal/Vulkan/GLES/DX12, half-res large-sigma blur, single-submission multi-dirty-rect batching, persistent GPU surface, GPU-resident Canvas 2D + lazy `Path2D`):

| 1080p Workload | Stage A+ CPU (4-core) | Stage B1 Metal | Stage B2 Metal | Speedup vs. CPU |
| --- | ---: | ---: | ---: | ---: |
| **Glassmorphism stress** (`1080×2252`, 6× `backdrop-filter: blur(22px)` + 3 moving orbs) | 146.75 ms (`6.8 FPS`) | 15.33 ms (`65 FPS`) | **10.08 ms** (min `9 ms`, **100–111 FPS**) | **14.56×** |
| **Multi-dirty-rect DOM game** (`1080×2252`, top HUD + bottom car) | 5.75 ms | 11.06 ms | **4.88 ms** (min `3 ms`) | **1.18×** (`2.27×` vs. B1) |
| **Full-res Canvas 2D stress** (`1032×1832`, 20 frames × 516 shapes = **10,320 shapes**, incl. cold Metal init + PNG encode) | 432 ms | — | **88 ms** (`4.4 ms/frame`) | **4.91×** |
| **Full-res single-frame Canvas 2D** (`1032×1832`, 1.89M px) | 5.56 ms | — | **5.38 ms** (min `4 ms`) | **1.03×** |

Pixel parity against CPU reference on `baize_home` (`1080×2340`, 2.53M px): `max_channel_diff = 3`, `mean = 0.17`, `diff_px_gt8 = 0`. On `glass_stress_blur22`: `max_channel_diff = 7`, `diff_px_gt8 = 0`.

### Native GPU WebGL2 3D, Multi-Touch & 48 kHz Web Audio (`v0.23.0` / Wave 26, `--features gpu`)

- **Real GPU WebGL2 3D + 2D HUD Compositing**: GLSL ES 3.00 → WGSL compilation (`naga`), shader pipeline cache, and zero-copy 3D + transparent 2D HUD overlay inside `ui_compositor` — verified on Three.js `moba-3d` scene (`66` draw calls / `42.9k` triangles) at **`60.24 FPS`**.
- **Multi-Touch (`touch.id` `0..9`) & Game-Loop Fidelity**: full `PointerEvent.pointerId` + `TouchEvent.{touches,changedTouches}` dispatch, `KeyboardEvent.repeat` + unified modifiers bitmask, 60 FPS rAF cadence, and per-frame CSS `transition: transform` interpolation.
- **Real-Time 48 kHz Stereo Web Audio**: native `AudioContext` DSP mixer wired to low-latency 48 kHz f32le 2ch 20 ms PCM output (`memfd_spsc` zero-copy ring + `audio_block` fallback).

### Real-Device ARM64 Hardware Vulkan (De-Androided Pixel 5 · Adreno 620, `v0.23.0`)

Measured on a 2020 Pixel 5 running bare Linux (`kernel 4.19`, zero Android framework) with a pure-Bionic 4-library `aarch64-linux-android` binary (`libc`/`libm`/`libdl`/`liblog`) driving stock Adreno 620 Vulkan (`/dev/kgsl-3d0`):

| 1080p Mobile Workload | CPU musl | Adreno 620 Vulkan | Speedup |
| --- | ---: | ---: | ---: |
| **Home screen warm frame** (`1080×2340`) | 142–179 ms | **62–73 ms** | **2.3×–2.7×** |
| **Glassmorphism stress** (`1080×2160`, `backdrop-filter: blur(24px)`) | 312–314 ms | **81–84 ms** | **3.85×** |

---

## 6. AI Agent E2E & Token Efficiency (Reproducible Locally)

Zero-dependency local benchmark (`node bench/agent-e2e/run_agent_bench.mjs --suite core` and `node examples/webmcp-demo/benchmark_vs_dom.mjs --rounds 5`):

| 10 Multi-Step Agent Tasks | Diting Native Primitives | CDP Screenshot + DOM Loop | Delta |
| --- | ---: | ---: | ---: |
| **Completion rate** | **10 / 10 (100%)** | 10 / 10 (100%) | Parity (0 hard failures) |
| **Engine E2E latency (`p50` / Total)** | **88.9 ms / 850.3 ms** | 186.8 ms / 1,661.7 ms | **1.95× faster** |
| **LLM context tokens (10 tasks)** | **1,517 tok** | 18,907 tok | **-92.0% (`12.5×` leaner)** |
| **Native WebMCP 2-stage flow** | **3 round-trips / 470 tok** | 14 round-trips / 3,551 tok | **-86.8% tokens** |

---

## 7. Generative UI Sandbox Runtime

| Measured Capability (`release` binary) | Result | Architecture |
| --- | ---: | --- |
| **Cold open** (`1080×2252` XRGB8888 SHM interactive app) | **65 ms** | Isolated `BrowserContext` + V8 + CSS/Layout/Paint |
| **Partial tap redraw** (`0.53%` of screen area) | **2 ms** | Multi-dirty-rect & scroll-shift rasterizer |
| **V8 infinite-loop kill** (`50 ms` interaction watchdog) | **52 ms** | Tiered watchdogs (`:8089` stays healthy) |
| **Idle CPU on static pages** | **0%** | Reactive `tokio::select!` event loop |
| **Memory & sandbox isolation** | **48 MB cap** | Per-surface strict V8 heap cap + offline sandbox + canonical `app_root` jail |

---

## 8. Reproduce Locally

```sh
# Build with full screenshot + GPU support
cargo build --release -p diting-browser --features stealth,screenshot,gpu

# 1. One-shot CLI smoke timing (no daemon needed)
time ./target/release/diting markdown https://example.com
time ./target/release/diting screenshot https://example.com -o /tmp/example.png
time ./target/release/diting pdf https://example.com -o /tmp/example.pdf

# 2. 10-task AI Agent E2E & token benchmark (zero npm deps)
node bench/agent-e2e/run_agent_bench.mjs --suite core

# 3. GPU unit & parity suite (Metal/Vulkan/GLES/DX12)
cargo test --release -p diting_gpu
```
