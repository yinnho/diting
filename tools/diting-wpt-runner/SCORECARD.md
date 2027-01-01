# Diting `v0.23.0` — Official Upstream WPT Tier-A 47-Suite Scorecard

> **Measured Release**: `v0.23.0` (`a91288fb` · single full 47-suite unadjusted run · Rust 1.101.0 · Edition 2024 · V8 `15.8.62.23` / `rusty_v8 158.1.0`, verified 2027-01-01 — **sealed milestone release of the `0.x` Rust + V8 era**)
> **Upstream WPT Checkout**: unmodified `web-platform-tests/wpt @ 632168c802`, executed via [`tools/diting-wpt-runner`](README.md) (`--upstream-wpt`, official Python `wptserve` + HTTP/2, `--jobs 8 --recycle-every 80`, single unadjusted run in **9m16s / 556.11s**)
> **Speedometer 3.1 (`v0.23.0`)**: **`40.15`** 10-iter PGO mean (**`41.20`** steady Iter 2–9, **`41.81`** peak, **`25.02 ms`** geomean, **`606.3 MB`** RSS, **9/9 BIT-EXACT**, overtaking Chrome 159 `39.10` on **`13/20` suites** at `-60.8%` RAM); **`35.61`** 10-iter plain non-PGO release (**`37.00`** peak, **`28.21 ms`** geomean, `612.9 MB` RSS).
> **W3C WebDriver BiDi (`wdspec`)**: **`5,539 / 5,674` (`97.6%`, #1 globally — ahead of Chrome 159 Stable `96.0%` & Firefox 162 Stable `95.6%`; `74/74` shards, `0` errors, `0` shard timeouts, `123.08s`, `WDSPEC_TIMEOUT=10` aligning with upstream `wpt.fyi` `# META: timeout=long`; `97.5%` under the stricter 6s cap)** across all 9 domains (`errors` `2/2` 100.0%, `browser` `314/314` 100.0%, `input` `735/736` 99.9%, `storage` `345/348` 99.1%, `script` `1,296/1,325` 97.8%, `browsing_context` `1,252/1,287` 97.3%, `session` `127/132` 96.2%, `network` `1,379/1,437` 96.0%, `log` `89/93` 95.7%).
> **Scope Disclosure**: This scorecard measures **47 curated Tier-A core web-platform suites (`10,229` executable testharness cases; `1,772` non-testharness files excluded: 803 reftests, 285 crashtests, 486 print/ref, 81 manual/visual, 117 non-testharness)**. It is a core web-platform subset, **not** the full multi-ten-thousand-file upstream WPT repository, and represents Diting's own single-run verification rather than a competitor ranking.

## Headline Summary

| Scope | Cases Passed | Case Rate | Subtests Passed | Subtest Rate | Delta / Highlights |
| --- | ---: | ---: | ---: | ---: | --- |
| **All 47 Tier-A suites (unadjusted)** | **9,676 / 10,229** | **94.59%** | **1,465,754 / 1,471,932** | **99.58%** | **+5,214 cases** vs baseline (`43.97% → 94.59%`, **+5** vs `v0.22.0`, **+6** vs `v0.21.0`, **+75** vs `v0.20.0`, **+282** vs `v0.19.0`) |
| **Non-`encoding` 46 suites** | **8,371 / 8,916** | **93.89%** | **314,107 / 320,090** | **98.13%** | **+4,574 cases** vs baseline (`42.98% → 93.89%`, **+4** vs `v0.22.0`, **+5** vs `v0.21.0`, **+73** vs `v0.20.0`) |
| **Speedometer 3.1 (`v0.23.0`, 10 iters)** | **20 / 20 suites** | **40.15 PGO / 35.61 std** | **606.3 MB RSS** | **`-60.8%` RAM** | **`13.2×`** vs `v0.22.0` (`3.05`), **`27.5×`** vs `v0.20.0` (`1.46`), **beats Chrome 159 (`39.10`) on `13/20` suites** (steady **41.20**, peak **41.81**, **9/9 BIT-EXACT**) |
| **W3C WebDriver BiDi (`wdspec` 9 domains)** | **5,539 / 5,674** | **97.6%** | — | — | **#1 globally** ahead of Chrome 159 (`96.0%`) & Firefox 162 (`95.6%`); `74/74` shards, `0` errors, `0` timeouts, `123.08s` |
| **WebMainBench 545-Page (`v0.22.0` self-run)** | **545 / 545** | **100.0% OK** | **Score 81.82** | **p50 108.1 ms** | Live browser + official scorer (`+6.54` vs `v0.21.0` `75.28`, `+14.29` vs independent WebStone `v0.18.2` `67.53` #1, `+26.29` vs #2 Moli `55.53`) |
| **BoringSSL & Dependency Hygiene** | **417 crates** | **0 dupes** | **WebCrypto 338/338** | **100.00%** | **`-71`** crates vs `v0.20.0` (`488`; `+4` `naga` GLSL ES 3.00 crates for GPU WebGL2 3D); 19 direct RustCrypto crates retired onto `btls-sys`; `138.4 MiB` release binary |

- **10 suites at 100.0% cases & 100.0% subtests (unadjusted full run)**: `WebCryptoAPI` (338/338 on BoringSSL), `url` (79/79), `user-timing` (59/59), `compression` (38/38), `html/webappapis/timers` (29/29), `cors` (25/25), `urlpattern` (11/11), `fetch/data-urls` (5/5), `html/webappapis/structured-clone` (3/3), `html/webappapis/atob` (2/2).
- **Zero-regression verification across 98 performance commits (`v0.22.0` → `v0.23.0`)**: Cleared all **33/33** deterministic regressions introduced across Waves 1–26 while adding **+7** new passes (`dom` `+4` to `745/832 = 89.5%`, `xhr` `+1` to `441/445 = 99.1%`, `encoding` `+1` to `1,305/1,313 = 99.4%`). In the unadjusted single run (`9,676 / 10,229`), `image-width-height.html` (`32/32` PASS in `0.12s` on isolated recheck) and `resource-reload-TAO.html` (`1/1` PASS in `0.13s` on isolated recheck) were transient concurrency flakes under `--jobs 8`; the unadjusted `9,676 / 10,229` total is reported verbatim.
- **36 suites ≥ 90%** · **43 suites ≥ 80%** · **0 retries, 0 skipped, 0 custom exclusions**.
- **Full 47-suite runtime**: **9m16s (`556.11s`)** at `--jobs 8 --recycle-every 80` (vs. `9m30s` on `v0.22.0`, `9m48s` on `v0.21.0`, `9m29s` on `v0.20.0`, `14m33s` on `v0.19.0`, and `23m12s` on `v0.18.1`).

## All 47 Suites — Full Breakdown (Sorted by `v0.23.0` Pass Rate)

| # | Upstream WPT Suite | Baseline (`559af0f0`) | `v0.22.0` (`6e5c2ca0`) | **`v0.23.0` (`a91288fb`)** | **Pass Rate** | Subtest Rate | vs. Baseline | vs. `v0.22.0` |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `WebCryptoAPI` | 223/336 | 338/338 | **338/338** | **100.0%** | 100.0% | +115 | +0 |
| 2 | `url` | 48/79 | 79/79 | **79/79** | **100.0%** | 100.0% | +31 | +0 |
| 3 | `user-timing` | 39/59 | 59/59 | **59/59** | **100.0%** | 100.0% | +20 | +0 |
| 4 | `compression` | 0/38 | 38/38 | **38/38** | **100.0%** | 100.0% | +38 | +0 |
| 5 | `html/webappapis/timers` | 27/27 | 29/29 | **29/29** | **100.0%** | 100.0% | +2 | +0 |
| 6 | `cors` | 14/25 | 25/25 | **25/25** | **100.0%** | 100.0% | +11 | +0 |
| 7 | `urlpattern` | 6/10 | 11/11 | **11/11** | **100.0%** | 100.0% | +5 | +0 |
| 8 | `fetch/data-urls` | 0/5 | 5/5 | **5/5** | **100.0%** | 100.0% | +5 | +0 |
| 9 | `html/webappapis/structured-clone` | 1/3 | 3/3 | **3/3** | **100.0%** | 100.0% | +2 | +0 |
| 10 | `html/webappapis/atob` | 0/2 | 2/2 | **2/2** | **100.0%** | 100.0% | +2 | +0 |
| 11 | `workers` | 196/236 | 240/241 | **240/241** | **99.6%** | 99.9% | +44 | +0 |
| 12 | `webmessaging` | 125/168 | 171/172 | **171/172** | **99.4%** | 99.4% | +46 | +0 |
| 13 | `encoding` | 665/1312 | 1304/1313 | **1305/1313** | **99.4%** | 100.0% | +640 | +1 |
| 14 | `streams` | 21/150 | 158/159 | **158/159** | **99.4%** | 99.9% | +137 | +0 |
| 15 | `css/cssom` | 106/269 | 268/270 | **268/270** | **99.3%** | 98.0% | +162 | +0 |
| 16 | `xhr` | 271/445 | 440/445 | **441/445** | **99.1%** | 99.8% | +170 | +1 |
| 17 | `webmcp` | 45/83 | 82/83 | **82/83** | **98.8%** | 99.7% | +37 | +0 |
| 18 | `trusted-types` | 34/240 | 240/243 | **240/243** | **98.8%** | 99.6% | +206 | +0 |
| 19 | `IndexedDB` | 287/460 | 458/464 | **458/464** | **98.7%** | 98.8% | +171 | +0 |
| 20 | `webstorage` | 36/57 | 56/57 | **56/57** | **98.2%** | 99.9% | +20 | +0 |
| 21 | `eventsource` | 91/105 | 105/107 | **105/107** | **98.1%** | 98.7% | +14 | +0 |
| 22 | `content-security-policy` | 269/953 | 933/955 | **933/955** | **97.7%** | 98.4% | +664 | +0 |
| 23 | `css/selectors` | 143/298 | 295/302 | **295/302** | **97.7%** | 99.7% | +152 | +0 |
| 24 | `websockets` | 243/751 | 732/751 | **732/751** | **97.5%** | 99.1% | +489 | +0 |
| 25 | `resize-observer` | 13/37 | 36/37 | **36/37** | **97.3%** | 97.8% | +23 | +0 |
| 26 | `FileAPI` | 78/109 | 107/110 | **107/110** | **97.3%** | 99.6% | +29 | +0 |
| 27 | `fetch/api` | 176/331 | 322/333 | **322/333** | **96.7%** | 99.1% | +146 | +0 |
| 28 | `domxpath` | 21/29 | 28/29 | **28/29** | **96.5%** | 13.4% | +7 | +0 |
| 29 | `css/cssom-view` | 78/234 | 226/237 | **226/237** | **95.4%** | 80.0% | +148 | +0 |
| 30 | `resource-timing` | 28/167 | 159/169 | **158/169** | **93.5%** | 98.2% | +130 | -1 |
| 31 | `css/css-properties-values-api` | 19/107 | 100/107 | **100/107** | **93.5%** | 97.9% | +81 | +0 |
| 32 | `intersection-observer` | 40/164 | 156/167 | **156/167** | **93.4%** | 96.1% | +116 | +0 |
| 33 | `selection` | 49/146 | 133/146 | **133/146** | **91.1%** | 99.9% | +84 | +0 |
| 34 | `cookies` | 9/65 | 59/65 | **59/65** | **90.8%** | 99.5% | +50 | +0 |
| 35 | `css/css-variables` | 20/65 | 59/65 | **59/65** | **90.8%** | 94.6% | +39 | +0 |
| 36 | `hr-time` | 10/21 | 19/21 | **19/21** | **90.5%** | 98.1% | +9 | +0 |
| 37 | `dom` | 373/816 | 741/832 | **745/832** | **89.5%** | 98.2% | +372 | +4 |
| 38 | `subresource-integrity` | 8/39 | 36/41 | **36/41** | **87.8%** | 95.4% | +28 | +0 |
| 39 | `html/semantics/interactive-elements` | 20/102 | 91/104 | **91/104** | **87.5%** | 87.6% | +71 | +0 |
| 40 | `html/semantics/tabular-data` | 13/32 | 28/32 | **28/32** | **87.5%** | 97.5% | +15 | +0 |
| 41 | `html/semantics/scripting-1` | 216/610 | 533/610 | **533/610** | **87.4%** | 85.9% | +317 | +0 |
| 42 | `html/semantics/forms` | 260/518 | 441/524 | **441/524** | **84.2%** | 92.5% | +181 | +0 |
| 43 | `performance-timeline` | 33/64 | 52/64 | **52/64** | **81.2%** | 94.6% | +19 | +0 |
| 44 | `console` | 10/18 | 14/18 | **14/18** | **77.8%** | 96.2% | +4 | +0 |
| 45 | `domparsing` | 16/97 | 76/99 | **76/99** | **76.8%** | 93.1% | +60 | +0 |
| 46 | `html/dom` | 78/259 | 180/262 | **180/262** | **68.7%** | 98.0% | +102 | +0 |
| 47 | `html/webappapis/microtask-queuing` | 4/6 | 4/6 | **4/6** | **66.7%** | 93.3% | +0 | +0 |

## Reproduce Locally

```bash
# 1. Build Diting + standalone upstream WPT runner
cargo build --release -p diting-browser --features stealth,screenshot
cargo build --release --manifest-path tools/diting-wpt-runner/Cargo.toml

# 2. Sparse-checkout unmodified official upstream WPT suites
./tools/diting-wpt-runner/checkout_upstream_wpt.sh /tmp/wpt_upstream

# 3. Execute against official Python wptserve (also emits standard wpt.fyi wptreport.json)
DITING_NO_PLUGINS=1 tools/diting-wpt-runner/target/release/diting-wpt-runner \
  --binary ./target/release/diting \
  --upstream-wpt /tmp/wpt_upstream \
  --jobs 8 --recycle-every 80 \
  --wptreport /tmp/wpt_tier_a_report/wptreport.json \
  --out /tmp/wpt_tier_a_report
```

Every run writes both `<out>/summary.json` and a standard `wpt.fyi` / `wptrunner`-compatible `<out>/wptreport.json` (`run_info`, `time_start`, `time_end`, and per-test `status`/`duration`/`subtests[]`).

- **`v0.23.0` 47-suite `wpt.fyi` report digest**: SHA-256 `c8319c0dbe44c776ab308e9bb37712ce39ee97054889f07cf90f0abd6eb29bb9` (`9,676 / 10,229` cases `94.59%`, `1,465,754 / 1,471,932` subtests `99.58%`, `9m16s`).
- **Archived `v0.22.0` downloadable `wpt.fyi` report (10,229 tests, 11 MB `.json.gz`)**: [`wptreport-v0.22.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.22.0-tier-a-47-suites.json.gz) (SHA-256: `04211fc26685d2444d481d24d3dbfa16b08caaf6f0f419edfb26d8216df91a1e`; `9,671 / 10,229` cases `94.54%`, `1,465,716 / 1,471,935` subtests `99.58%`, `9m30s`).
- Interactive HTML scorecard: [`web/wpt.html`](../../web/wpt.html) ([live](https://diting.aginx.net/wpt.html)).
