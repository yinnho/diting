# Diting Phase 12 (`ebf2d8cb` / `main`) — Official Upstream WPT Tier-A 47-Suite Scorecard

> **Measured Commit**: `ebf2d8cb` (single full 47-suite unadjusted run, verified 2026-12-22; current GitHub release is `v0.18.0`, next release pending)
> **Upstream WPT Checkout**: unmodified `web-platform-tests/wpt @ 006e026e82`, executed via [`tools/diting-wpt-runner`](README.md) (`--upstream-wpt`, official Python `wptserve` + HTTP/2, `--jobs 8 --recycle-every 80`, `DITING_NO_PLUGINS=1`, single unadjusted run in 23m12s / 1,392.5s)
> **Scope Disclosure**: This scorecard measures **47 curated Tier-A core web-platform suites (`10,167` executable testharness cases; `1,757` non-testharness files excluded: 801 reftests, 273 crashtests, 485 print/ref, 81 manual/visual, 117 non-testharness)**. It is a core web-platform subset, **not** the full multi-ten-thousand-file upstream WPT repository, and represents Diting's own single-run verification rather than a competitor ranking.

## Headline Summary

| Scope | Cases Passed | Case Rate | Subtests Passed | Subtest Rate | Delta vs. Baseline (`559af0f0`) |
| --- | ---: | ---: | ---: | ---: | ---: |
| **All 47 Tier-A suites (unadjusted)** | **8,463 / 10,167** | **83.24%** | **1,455,395 / 1,468,962** | **99.08%** | **+4,001 cases** (43.97% → 83.24%, **+207** vs `v0.16.0`, **+338** vs `v0.18.0`, **+1,104** vs `v0.15.0`) |
| **Non-`encoding` 46 suites** | **7,163 / 8,855** | **80.89%** | **303,754 / 317,177** | **95.77%** | **+3,366 cases** (42.98% → 80.89%, **+201** vs `v0.16.0`) |
| **18-suite baseline (`@ 645ac95d20`)** | **867 / 870** | **99.66%** | **65,660 / 65,664** | **99.99%** | Matches **100%** of Chrome 157's 867-case ceiling |
| **`moli-wpt-compat` (1,311 fixtures, 60s cap)** | **1,281 / 1,311** | **97.71%** | **139,123 / 139,200** | **99.94%** | 34 core sub-suites at 100% |

- **8 suites at 100.0% cases & 100.0% subtests**: `WebCryptoAPI` (338/338), `user-timing` (59/59), `compression` (38/38, +2), `html/webappapis/timers` (27/27), `urlpattern` (10/10), `fetch/data-urls` (5/5, +1), `html/webappapis/structured-clone` (3/3), `html/webappapis/atob` (2/2).
- **16 suites ≥ 90%** · **29 suites ≥ 80%** · **25 suites gained vs. `v0.16.0` · 27 suites gained vs. `v0.18.0`** · **0 retries, 0 skipped, 0 custom exclusions**.

## All 47 Suites — Full Breakdown (Sorted by Phase 12 Pass Rate)

| # | Upstream WPT Suite | Baseline (`559af0f0`) | `v0.16.0` (`5c113cca`) | **Phase 12 (`ebf2d8cb`)** | **Pass Rate** | Subtest Rate | vs. Baseline | vs. `v0.16.0` |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `WebCryptoAPI` | 223/336 | 338/338 | **338/338** | **100.0%** | 100.0% | +115 | +0 |
| 2 | `user-timing` | 39/59 | 59/59 | **59/59** | **100.0%** | 100.0% | +20 | +0 |
| 3 | `compression` | 0/38 | 36/38 | **38/38** | **100.0%** | 100.0% | +38 | +2 |
| 4 | `html/webappapis/timers` | 27/27 | 27/27 | **27/27** | **100.0%** | 100.0% | +0 | +0 |
| 5 | `urlpattern` | 6/10 | 10/10 | **10/10** | **100.0%** | 100.0% | +4 | +0 |
| 6 | `fetch/data-urls` | 0/5 | 4/5 | **5/5** | **100.0%** | 100.0% | +5 | +1 |
| 7 | `html/webappapis/structured-clone` | 1/3 | 3/3 | **3/3** | **100.0%** | 100.0% | +2 | +0 |
| 8 | `html/webappapis/atob` | 0/2 | 2/2 | **2/2** | **100.0%** | 100.0% | +2 | +0 |
| 9 | `encoding` | 665/1312 | 1294/1312 | **1300/1312** | **99.1%** | 100.0% | +635 | +6 |
| 10 | `eventsource` | 91/105 | 103/105 | **103/105** | **98.1%** | 98.7% | +12 | +0 |
| 11 | `domxpath` | 21/29 | 28/29 | **28/29** | **96.5%** | 13.2% | +7 | +0 |
| 12 | `IndexedDB` | 287/460 | 410/462 | **428/462** | **92.6%** | 97.5% | +141 | +18 |
| 13 | `subresource-integrity` | 8/39 | 36/39 | **36/39** | **92.3%** | 97.0% | +28 | +0 |
| 14 | `webmessaging` | 125/168 | 151/168 | **155/168** | **92.3%** | 92.4% | +30 | +4 |
| 15 | `cors` | 14/25 | 21/25 | **23/25** | **92.0%** | 98.9% | +9 | +2 |
| 16 | `xhr` | 271/445 | 403/445 | **408/445** | **91.7%** | 96.2% | +137 | +5 |
| 17 | `workers` | 196/236 | 202/236 | **212/236** | **89.8%** | 95.6% | +16 | +10 |
| 18 | `streams` | 21/150 | 141/157 | **141/157** | **89.8%** | 96.5% | +120 | +0 |
| 19 | `trusted-types` | 34/240 | 209/240 | **211/240** | **87.9%** | 97.5% | +177 | +2 |
| 20 | `html/semantics/tabular-data` | 13/32 | 28/32 | **28/32** | **87.5%** | 95.7% | +15 | +0 |
| 21 | `webmcp` | 45/83 | 75/83 | **71/83** | **85.5%** | 93.2% | +26 | -4 |
| 22 | `FileAPI` | 78/109 | 93/109 | **93/109** | **85.3%** | 92.4% | +15 | +0 |
| 23 | `content-security-policy` | 269/953 | 769/951 | **809/951** | **85.1%** | 92.5% | +540 | +40 |
| 24 | `webstorage` | 36/57 | 47/57 | **48/57** | **84.2%** | 99.3% | +12 | +1 |
| 25 | `fetch/api` | 176/331 | 274/333 | **280/333** | **84.1%** | 95.8% | +104 | +6 |
| 26 | `dom` | 373/816 | 656/821 | **684/821** | **83.3%** | 97.5% | +311 | +28 |
| 27 | `css/selectors` | 143/298 | 244/298 | **248/298** | **83.2%** | 97.3% | +105 | +4 |
| 28 | `hr-time` | 10/21 | 18/21 | **17/21** | **81.0%** | 91.4% | +7 | -1 |
| 29 | `selection` | 49/146 | 119/146 | **118/146** | **80.8%** | 99.7% | +69 | -1 |
| 30 | `performance-timeline` | 33/64 | 49/64 | **50/64** | **78.1%** | 93.8% | +17 | +1 |
| 31 | `console` | 10/18 | 14/18 | **14/18** | **77.8%** | 96.2% | +4 | +0 |
| 32 | `css/cssom` | 106/269 | 205/269 | **204/269** | **75.8%** | 82.0% | +98 | -1 |
| 33 | `html/semantics/scripting-1` | 216/610 | 441/611 | **461/611** | **75.5%** | 79.5% | +245 | +20 |
| 34 | `websockets` | 243/751 | 561/751 | **565/751** | **75.2%** | 86.6% | +322 | +4 |
| 35 | `html/semantics/forms` | 260/518 | 356/520 | **371/520** | **71.3%** | 87.1% | +111 | +15 |
| 36 | `url` | 48/79 | 56/79 | **56/79** | **70.9%** | 86.2% | +8 | +0 |
| 37 | `intersection-observer` | 40/164 | 115/164 | **115/164** | **70.1%** | 78.6% | +75 | +0 |
| 38 | `css/css-properties-values-api` | 19/107 | 75/107 | **75/107** | **70.1%** | 69.2% | +56 | +0 |
| 39 | `html/webappapis/microtask-queuing` | 4/6 | 4/6 | **4/6** | **66.7%** | 93.3% | +0 | +0 |
| 40 | `resize-observer` | 13/37 | 23/37 | **24/37** | **64.9%** | 85.8% | +11 | +1 |
| 41 | `resource-timing` | 28/167 | 97/167 | **107/167** | **64.1%** | 80.0% | +79 | +10 |
| 42 | `css/cssom-view` | 78/234 | 148/234 | **149/234** | **63.7%** | 68.2% | +71 | +1 |
| 43 | `cookies` | 9/65 | 29/65 | **41/65** | **63.1%** | 90.8% | +32 | +12 |
| 44 | `domparsing` | 16/97 | 44/97 | **59/97** | **60.8%** | 63.8% | +43 | +15 |
| 45 | `html/semantics/interactive-elements` | 20/102 | 61/104 | **60/104** | **57.7%** | 62.0% | +40 | -1 |
| 46 | `html/dom` | 78/259 | 143/258 | **148/258** | **57.4%** | 98.0% | +70 | +5 |
| 47 | `css/css-variables` | 20/65 | 35/65 | **37/65** | **56.9%** | 72.5% | +17 | +2 |

## Reproduce Locally

```bash
# 1. Build Diting + standalone upstream WPT runner
cargo build --release -p diting-browser --features stealth,screenshot
cargo build --release --manifest-path tools/diting-wpt-runner/Cargo.toml

# 2. Sparse-checkout unmodified official upstream WPT suites
./tools/diting-wpt-runner/checkout_upstream_wpt.sh /tmp/wpt_upstream

# 3. Execute against official Python wptserve
DITING_NO_PLUGINS=1 tools/diting-wpt-runner/target/release/diting-wpt-runner \
  --binary ./target/release/diting \
  --upstream-wpt /tmp/wpt_upstream \
  --jobs 8 --recycle-every 80 \
  --out /tmp/wpt_tier_a_report
```

Interactive HTML version: [`web/wpt.html`](../../web/wpt.html).
