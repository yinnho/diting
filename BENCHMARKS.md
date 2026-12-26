# Benchmarks

Reproducible performance, memory, token-efficiency, and hardware GPU rasterization measurements for **Diting** (Rust 1.101.0 · V8 15.8 / Chrome 158 · zero Chromium).

---

## 1. Web Fetch & Extraction (Independent Third-Party WebStone)

Measured independently by the [WebStone](https://webstone.lexmount.io/?track=webfetch) maintainers (`v0.18.2`):

| Benchmark | Diting | Moli | Chromium 156 | Lightpanda | Speedup vs. Chromium |
| --- | ---: | ---: | ---: | ---: | ---: |
| **WebMainBench overall (545 pages)** | **67.53** | 55.53 | 49.86 | 47.27 | **+17.67 pts (#1)** |
| **WebMainBench p50 latency** | **103 ms** | 453 ms | 1,463 ms | — | **14.2× faster** |
| **Formulas / Code / Text** | **86.70 / 91.13 / 60.33** | — | — | — | — |
| **LexBench Web Fetch (532 live tasks)** | **69.2% Full / 83.3% Main** | — | — | — | **#1 of 6 local configs** |

---

## 2. Memory Footprint & Multi-Tab Density

Measured on Apple Silicon (`vmmap` PhysFP / RSS, release binary, `DITING_EPHEMERAL=1`, V8 pointer compression + `mimalloc`, `DITING_CONTEXTS_PER_ISOLATE=4` default / `8` high-density):

| Scenario | Diting (`K=4` default) | Diting (`K=8` high-density) | Headless Chrome (typical) |
| --- | ---: | ---: | ---: |
| **Cold start (0 tabs)** | **7.2 MB PhysFP** (`11.9 MB` RSS) | **7.1 MB PhysFP** (`11.8 MB` RSS) | ~820 MB |
| **5 concurrent V8 tabs** | **42.9 MB** | **33.3 MB** | ~1.2+ GB |
| **10 concurrent V8 tabs** | **67.5 MB** (`117.9 MB` RSS) | **56.2 MB** (`104.6 MB` RSS) | ~1.8+ GB |
| **Marginal cost per V8 tab** | **+5.00 MB / tab** | **+3.74 MB / tab** | ~150–200 MB / tab |
| **After closing all 10 tabs** | **14.9 MB** (`-92.7%` reclaim) | **15.3 MB** (`-92.5%` reclaim) | — |
| **Heavy GitHub SPA (3,077 DOM nodes)** | **84.9 MB live → 23.7 MB closed** | **90.3 MB live → 22.8 MB closed** | ~400+ MB |

---

## 3. DOM / CSS / Layout Microbenchmarks (Rust 1.101.0 + V8 15.8)

Apple Silicon release binary (`v0.19.0` vs. `v0.18.5` baseline):

| Workload | Before | Diting `v0.19.0` | Speedup |
| --- | ---: | ---: | ---: |
| **Tailwind 4K style + layout** | 570.6 ms | **108.7 ms** | **5.25×** |
| **`dispatchEvent` 5,000 events** | 192.63 ms | **19.25 ms** | **10.0×** |
| **`getComputedStyle` 1,500 nodes** | 39.75 ms | **15.75 ms** | **2.52×** |
| **Reflow 5×** | 108.4 ms | **67.5 ms** | **-37.7%** |
| **Cold start** | — | **77.0 ms** | — |
| **Static PNG screenshot (CPU)** | — | **11.3 ms** | — |

---

## 4. Hardware GPU 2D & Canvas 2D Rasterization (Stage B2, `--features gpu`)

Measured on **Apple M1 Pro (Metal)** at **1080p** (`1080×2252` / `1032×1832`) in release mode comparing Diting's multi-core CPU rasterizer (Stage A+) vs. Stage B1 vs. Stage B2 (`wgpu` Metal/Vulkan/GLES/DX12, half-res large-sigma blur, single-submission multi-dirty-rect batching, persistent GPU surface, GPU-resident Canvas 2D + lazy `Path2D`):

| 1080p Workload | Stage A+ CPU (4-core) | Stage B1 Metal | Stage B2 Metal | Speedup vs. CPU |
| --- | ---: | ---: | ---: | ---: |
| **Glassmorphism stress** (`1080×2252`, 6× `backdrop-filter: blur(22px)` + 3 moving orbs) | 146.75 ms (`6.8 FPS`) | 15.33 ms (`65 FPS`) | **10.08 ms** (min `9 ms`, **100–111 FPS**) | **14.56×** |
| **Multi-dirty-rect DOM game** (`1080×2252`, top HUD + bottom car) | 5.75 ms | 11.06 ms | **4.88 ms** (min `3 ms`) | **1.18×** (`2.27×` vs. B1) |
| **Full-res Canvas 2D stress** (`1032×1832`, 20 frames × 516 shapes = **10,320 shapes**, incl. cold Metal init + PNG encode) | 432 ms | — | **88 ms** (`4.4 ms/frame`) | **4.91×** |
| **Full-res single-frame Canvas 2D** (`1032×1832`, 1.89M px) | 5.56 ms | — | **5.38 ms** (min `4 ms`) | **1.03×** |

Pixel parity against CPU reference on `baize_home` (`1080×2340`, 2.53M px): `max_channel_diff = 3`, `mean = 0.17`, `diff_px_gt8 = 0`. On `glass_stress_blur22`: `max_channel_diff = 7`, `diff_px_gt8 = 0`.

---

## 5. AI Agent E2E & Token Efficiency (Reproducible Locally)

Zero-dependency local benchmark (`node bench/agent-e2e/run_agent_bench.mjs --suite core` and `node examples/webmcp-demo/benchmark_vs_dom.mjs --rounds 5`):

| 10 Multi-Step Agent Tasks | Diting Native Primitives | CDP Screenshot + DOM Loop | Delta |
| --- | ---: | ---: | ---: |
| **Completion rate** | **10 / 10 (100%)** | 10 / 10 (100%) | Parity |
| **Engine E2E latency (`p50` / Total)** | **88.9 ms / 850.3 ms** | 186.8 ms / 1,661.7 ms | **1.95× faster** |
| **LLM context tokens** | **1,517 tok** | 18,907 tok | **-92.0% (`12.5×` leaner)** |
| **Native WebMCP 2-stage flow** | **3 round-trips / 470 tok** | 14 round-trips / 3,551 tok | **-86.8% tokens** |

---

## 6. Reproduce Locally

```sh
# Build with full screenshot + GPU support
cargo build --release -p diting-browser --features stealth,screenshot,gpu

# 1. One-shot CLI smoke timing (no daemon needed)
time ./target/release/diting markdown https://example.com
time ./target/release/diting screenshot https://example.com -o /tmp/example.png
time ./target/release/diting pdf https://example.com -o /tmp/example.pdf

# 2. 10-task AI Agent E2E & token benchmark (zero npm deps)
node bench/agent-e2e/run_agent_bench.mjs --suite core

# 3. GPU unit & parity suite (11 tests, Metal/Vulkan/GLES/DX12)
cargo test --release -p diting_gpu
```
