# Diting `v0.16.0-dev` (Phase 11) — Official Upstream WPT Tier-A 47-Suite Scorecard

> **Measured Commit**: `5c113cca` (full 47-suite unadjusted run, verified 2026-12-17; 6 remaining cross-track regressions fixed & verified 6/6 PASS solo in `34410c5b`)  
> **Upstream WPT Checkout**: unmodified `web-platform-tests/wpt @ 006e026e82`, executed via [`tools/diting-wpt-runner`](README.md) (`--upstream-wpt`, official Python `wptserve` + HTTP/2, `--jobs 8 --recycle-every 80`, single unadjusted run in 34m00s)  
> **Scope Disclosure**: This scorecard measures **47 curated Tier-A core web-platform suites (`10,167` executable testharness cases; `1,757` non-testharness files excluded: 801 reftests, 273 crashtests, 485 print/ref, 81 manual/visual, 117 non-testharness)**. It is a core web-platform subset, **not** the full multi-ten-thousand-file upstream WPT repository, and represents Diting's own single-run verification rather than a competitor ranking.

## Headline Summary

| Scope | Cases Passed | Case Rate | Subtests Passed | Subtest Rate | Delta vs. Baseline (`559af0f0`) |
| --- | ---: | ---: | ---: | ---: | ---: |
| **All 47 Tier-A suites (unadjusted)** | **8,256 / 10,167** | **81.20%** | **1,449,414 / 1,465,330** | **98.91%** | **+3,794 cases** (43.97% → 81.20%, **+897** vs `v0.15.0`) |
| **Non-`encoding` 46 suites** | **6,962 / 8,855** | **78.62%** | **297,817 / 313,602** | **94.97%** | **+3,165 cases** (42.98% → 78.62%) |
| **18-suite baseline (`@ 645ac95d20`)** | **867 / 870** | **99.66%** | **65,660 / 65,664** | **99.99%** | Matches **100%** of Chrome 157's 867-case ceiling |
| **`moli-wpt-compat` (1,311 fixtures, 60s cap)** | **1,281 / 1,311** | **97.71%** | **139,123 / 139,200** | **99.94%** | 34 core sub-suites at 100% |

- **6 suites at 100.0% cases & 100.0% subtests**: `WebCryptoAPI` (338/338), `html/webappapis/atob` (2/2), `html/webappapis/structured-clone` (3/3), `html/webappapis/timers` (27/27), `urlpattern` (10/10), `user-timing` (59/59).
- **13 suites ≥ 90%** · **28 suites ≥ 80%** · **0 retries, 0 custom exclusions**.

## All 47 Suites — Full Breakdown (Sorted by Phase 11 Pass Rate)

| # | Upstream WPT Suite | Baseline (`559af0f0`) | `v0.15.0` (`4d279c2f`) | **Phase 11 (`5c113cca`)** | **Pass Rate** | Subtest Rate | vs. Baseline | vs. `v0.15.0` |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `WebCryptoAPI` | 223/336 | 263/338 | **338/338** | **100.0%** | 100.0% | +115 | +75 |
| 2 | `user-timing` | 39/59 | 59/59 | **59/59** | **100.0%** | 100.0% | +20 | +0 |
| 3 | `html/webappapis/timers` | 27/27 | 27/27 | **27/27** | **100.0%** | 100.0% | +0 | +0 |
| 4 | `urlpattern` | 6/10 | 10/10 | **10/10** | **100.0%** | 100.0% | +4 | +0 |
| 5 | `html/webappapis/structured-clone` | 1/3 | 3/3 | **3/3** | **100.0%** | 100.0% | +2 | +0 |
| 6 | `html/webappapis/atob` | 0/2 | 2/2 | **2/2** | **100.0%** | 100.0% | +2 | +0 |
| 7 | `encoding` | 665/1312 | 1280/1312 | **1294/1312** | **98.6%** | 100.0% | +629 | +14 |
| 8 | `eventsource` | 91/105 | 103/105 | **103/105** | **98.1%** | 98.7% | +12 | +0 |
| 9 | `domxpath` | 21/29 | 28/29 | **28/29** | **96.6%** | 13.1% | +7 | +0 |
| 10 | `compression` | 0/38 | 36/38 | **36/38** | **94.7%** | 99.4% | +36 | +0 |
| 11 | `subresource-integrity` | 8/39 | 8/39 | **36/39** | **92.3%** | 97.0% | +28 | +28 |
| 12 | `xhr` | 271/445 | 399/445 | **403/445** | **90.6%** | 95.1% | +132 | +4 |
| 13 | `webmcp` | 45/83 | 75/83 | **75/83** | **90.4%** | 93.5% | +30 | +0 |
| 14 | `webmessaging` | 125/168 | 152/168 | **151/168** | **89.9%** | 91.7% | +26 | -1 |
| 15 | `streams` | 21/150 | 107/157 | **141/157** | **89.8%** | 96.6% | +120 | +34 |
| 16 | `IndexedDB` | 287/460 | 411/462 | **410/462** | **88.7%** | 97.6% | +123 | -1 |
| 17 | `html/semantics/tabular-data` | 13/32 | 13/32 | **28/32** | **87.5%** | 95.7% | +15 | +15 |
| 18 | `trusted-types` | 34/240 | 153/240 | **209/240** | **87.1%** | 97.2% | +175 | +56 |
| 19 | `hr-time` | 10/21 | 18/21 | **18/21** | **85.7%** | 90.5% | +8 | +0 |
| 20 | `workers` | 196/236 | 203/236 | **202/236** | **85.6%** | 90.2% | +6 | -1 |
| 21 | `FileAPI` | 78/109 | 93/109 | **93/109** | **85.3%** | 91.7% | +15 | +0 |
| 22 | `cors` | 14/25 | 21/25 | **21/25** | **84.0%** | 98.7% | +7 | +0 |
| 23 | `webstorage` | 36/57 | 47/57 | **47/57** | **82.5%** | 99.2% | +11 | +0 |
| 24 | `fetch/api` | 176/331 | 259/333 | **274/333** | **82.3%** | 93.8% | +98 | +15 |
| 25 | `css/selectors` | 143/298 | 224/298 | **244/298** | **81.9%** | 97.3% | +101 | +20 |
| 26 | `selection` | 49/146 | 101/146 | **119/146** | **81.5%** | 99.5% | +70 | +18 |
| 27 | `content-security-policy` | 269/953 | 623/951 | **769/951** | **80.9%** | 88.9% | +500 | +146 |
| 28 | `fetch/data-urls` | 0/5 | 4/5 | **4/5** | **80.0%** | 99.4% | +4 | +0 |
| 29 | `dom` | 373/816 | 576/821 | **656/821** | **79.9%** | 96.0% | +283 | +80 |
| 30 | `console` | 10/18 | 14/18 | **14/18** | **77.8%** | 96.2% | +4 | +0 |
| 31 | `performance-timeline` | 33/64 | 51/64 | **49/64** | **76.6%** | 91.1% | +16 | -2 |
| 32 | `css/cssom` | 106/269 | 172/269 | **205/269** | **76.2%** | 82.0% | +99 | +33 |
| 33 | `websockets` | 243/751 | 413/751 | **561/751** | **74.7%** | 86.3% | +318 | +148 |
| 34 | `html/semantics/scripting-1` | 216/610 | 351/611 | **441/611** | **72.2%** | 79.9% | +225 | +90 |
| 35 | `url` | 48/79 | 56/79 | **56/79** | **70.9%** | 85.9% | +8 | +0 |
| 36 | `intersection-observer` | 40/164 | 84/164 | **115/164** | **70.1%** | 79.2% | +75 | +31 |
| 37 | `css/css-properties-values-api` | 19/107 | 70/107 | **75/107** | **70.1%** | 69.2% | +56 | +5 |
| 38 | `html/semantics/forms` | 260/518 | 337/520 | **356/520** | **68.5%** | 79.9% | +96 | +19 |
| 39 | `html/webappapis/microtask-queuing` | 4/6 | 4/6 | **4/6** | **66.7%** | 93.3% | +0 | +0 |
| 40 | `css/cssom-view` | 78/234 | 130/234 | **148/234** | **63.2%** | 68.2% | +70 | +18 |
| 41 | `resize-observer` | 13/37 | 23/37 | **23/37** | **62.2%** | 84.5% | +10 | +0 |
| 42 | `html/semantics/interactive-elements` | 20/102 | 49/104 | **61/104** | **58.7%** | 62.0% | +41 | +12 |
| 43 | `resource-timing` | 28/167 | 82/167 | **97/167** | **58.1%** | 64.6% | +69 | +15 |
| 44 | `html/dom` | 78/259 | 136/258 | **143/258** | **55.4%** | 98.1% | +65 | +7 |
| 45 | `css/css-variables` | 20/65 | 23/65 | **35/65** | **53.8%** | 71.8% | +15 | +12 |
| 46 | `domparsing` | 16/97 | 40/97 | **44/97** | **45.4%** | 48.6% | +28 | +4 |
| 47 | `cookies` | 9/65 | 26/65 | **29/65** | **44.6%** | 80.3% | +20 | +3 |

## Reproduce Locally

```bash
# 1. Build Diting + standalone upstream WPT runner
cargo build --release -p diting-browser --features stealth,screenshot
cargo build --release --manifest-path tools/diting-wpt-runner/Cargo.toml

# 2. Sparse-checkout unmodified official upstream WPT suites
./tools/diting-wpt-runner/checkout_upstream_wpt.sh /tmp/wpt_upstream

# 3. Execute against official Python wptserve
tools/diting-wpt-runner/target/release/diting-wpt-runner \
  --binary ./target/release/diting \
  --upstream-wpt /tmp/wpt_upstream \
  --jobs 8 --recycle-every 80 \
  --out /tmp/wpt_tier_a_report
```

Interactive HTML version: [`web/wpt.html`](../../web/wpt.html).
