# Diting `v0.15.0` — Official Upstream WPT Tier-A 47-Suite Scorecard

> **Release**: [`v0.15.0`](https://github.com/yinnho/diting/releases/tag/v0.15.0) (engine binary commit `4d279c2f`, verified 2026-12-16)  
> **Upstream WPT Checkout**: unmodified `web-platform-tests/wpt @ 006e026e82`, executed via [`tools/diting-wpt-runner`](README.md) (`--upstream-wpt`, official Python `wptserve`, `--jobs 8 --recycle-every 80`, single unadjusted run in 35m29s)  
> **Scope Disclosure**: This scorecard measures **47 curated Tier-A core web-platform suites (`10,167` executable testharness cases; `1,757` non-testharness files excluded: 801 reftests, 273 crashtests, 485 print/ref, 81 manual/visual, 117 non-testharness)**. It is a core web-platform subset, **not** the full multi-ten-thousand-file upstream WPT repository, and represents Diting's own single-run verification rather than a competitor ranking.

![Diting v0.15.0 progress across 47 curated Tier-A official upstream WPT suites: 43.97% to 72.38% (7,359 / 10,167 cases, 97.77% subtests)](../../web/charts/fig4-wpt-tier-a-evolution-en.png)

## Headline Summary

| Scope | Cases Passed | Case Rate | Subtests Passed | Subtest Rate | Delta vs. Baseline (`559af0f0`) |
| --- | ---: | ---: | ---: | ---: | ---: |
| **All 47 Tier-A suites (unadjusted)** | **7,359 / 10,167** | **72.38%** | **1,429,688 / 1,462,366** | **97.77%** | **+2,897 cases** (43.97% → 72.38%) |
| **Non-`encoding` 46 suites** | **6,079 / 8,855** | **68.65%** | **279,465 / 311,961** | **89.58%** | **+2,282 cases** (42.98% → 68.65%) |
| **18-suite baseline (`@ 645ac95d20`)** | **867 / 870** | **99.66%** | **65,660 / 65,664** | **99.99%** | Matches **100%** of Chrome 157's 867-case ceiling |
| **`moli-wpt-compat` (1,311 fixtures, 60s cap)** | **1,281 / 1,311** | **97.71%** | **139,123 / 139,200** | **99.94%** | 34 core sub-suites at 100% |

- **5 suites at 100.0% cases & 100.0% subtests**: `html/webappapis/atob` (2/2), `html/webappapis/structured-clone` (3/3), `html/webappapis/timers` (27/27), `urlpattern` (10/10), `user-timing` (59/59).
- **11 suites ≥ 90%** · **19 suites ≥ 80%** · **0 retries, 0 custom exclusions**.

## All 47 Suites — Full Breakdown (Sorted by `v0.15.0` Pass Rate)

| # | Upstream WPT Suite | Baseline (`559af0f0`) | Phase 8 (`0e18d378`) | **`v0.15.0` (`4d279c2f`)** | **Pass Rate** | Subtest Rate | vs. Baseline | vs. Ph8 |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `html/webappapis/atob` | 0/2 | 2/2 | **2/2** | **100.0%** | 100.0% | +2 | 0 |
| 2 | `html/webappapis/structured-clone` | 1/3 | 3/3 | **3/3** | **100.0%** | 100.0% | +2 | 0 |
| 3 | `html/webappapis/timers` | 27/27 | 27/27 | **27/27** | **100.0%** | 100.0% | 0 | 0 |
| 4 | `urlpattern` | 6/10 | 10/10 | **10/10** | **100.0%** | 100.0% | +4 | 0 |
| 5 | `user-timing` | 39/59 | 59/59 | **59/59** | **100.0%** | 100.0% | +20 | 0 |
| 6 | `eventsource` | 91/105 | 102/105 | **103/105** | **98.1%** | 98.7% | +12 | +1 |
| 7 | `encoding` | 665/1312 | 1282/1312 | **1280/1312** | **97.6%** | 100.0% | +615 | -2 |
| 8 | `domxpath` | 21/29 | 28/29 | **28/29** | **96.6%** | 13.1% | +7 | 0 |
| 9 | `compression` | 0/38 | 36/38 | **36/38** | **94.7%** | 99.4% | +36 | 0 |
| 10 | `webmessaging` | 125/168 | 152/168 | **152/168** | **90.5%** | 91.5% | +27 | 0 |
| 11 | `webmcp` | 45/83 | 75/83 | **75/83** | **90.4%** | 93.5% | +30 | 0 |
| 12 | `xhr` | 271/445 | 385/445 | **399/445** | **89.7%** | 94.9% | +128 | +14 |
| 13 | `IndexedDB` | 287/460 | 411/462 | **411/462** | **89.0%** | 97.5% | +124 | 0 |
| 14 | `workers` | 196/236 | 203/236 | **203/236** | **86.0%** | 90.3% | +7 | 0 |
| 15 | `hr-time` | 10/21 | 15/21 | **18/21** | **85.7%** | 90.5% | +8 | +3 |
| 16 | `FileAPI` | 78/109 | 91/109 | **93/109** | **85.3%** | 91.6% | +15 | +2 |
| 17 | `cors` | 14/25 | 20/25 | **21/25** | **84.0%** | 98.7% | +7 | +1 |
| 18 | `webstorage` | 36/57 | 47/57 | **47/57** | **82.5%** | 99.2% | +11 | 0 |
| 19 | `fetch/data-urls` | 0/5 | 4/5 | **4/5** | **80.0%** | 99.4% | +4 | 0 |
| 20 | `performance-timeline` | 33/64 | 51/64 | **51/64** | **79.7%** | 94.2% | +18 | 0 |
| 21 | `WebCryptoAPI` | 223/336 | 263/338 | **263/338** | **77.8%** | 82.6% | +40 | 0 |
| 22 | `console` | 10/18 | 14/18 | **14/18** | **77.8%** | 96.2% | +4 | 0 |
| 23 | `fetch/api` | 176/331 | 241/333 | **259/333** | **77.8%** | 90.2% | +83 | +18 |
| 24 | `css/selectors` | 143/298 | 186/298 | **224/298** | **75.2%** | 87.3% | +81 | +38 |
| 25 | `url` | 48/79 | 56/79 | **56/79** | **70.9%** | 85.9% | +8 | 0 |
| 26 | `dom` | 373/816 | 558/821 | **576/821** | **70.2%** | 93.8% | +203 | +18 |
| 27 | `selection` | 49/146 | 101/146 | **101/146** | **69.2%** | 99.2% | +52 | 0 |
| 28 | `streams` | 21/150 | 91/157 | **107/157** | **68.2%** | 86.2% | +86 | +16 |
| 29 | `html/webappapis/microtask-queuing` | 4/6 | 4/6 | **4/6** | **66.7%** | 93.3% | 0 | 0 |
| 30 | `content-security-policy` | 269/953 | 474/951 | **623/951** | **65.5%** | 79.1% | +354 | +149 |
| 31 | `css/css-properties-values-api` | 19/107 | 20/107 | **70/107** | **65.4%** | 66.4% | +51 | +50 |
| 32 | `html/semantics/forms` | 260/518 | 317/520 | **337/520** | **64.8%** | 78.6% | +77 | +20 |
| 33 | `css/cssom` | 106/269 | 142/269 | **172/269** | **63.9%** | 80.3% | +66 | +30 |
| 34 | `trusted-types` | 34/240 | 112/240 | **153/240** | **63.7%** | 85.8% | +119 | +41 |
| 35 | `resize-observer` | 13/37 | 22/37 | **23/37** | **62.2%** | 84.5% | +10 | +1 |
| 36 | `html/semantics/scripting-1` | 216/610 | 269/609 | **351/611** | **57.4%** | 77.0% | +135 | +82 |
| 37 | `css/cssom-view` | 78/234 | 122/234 | **130/234** | **55.6%** | 64.6% | +52 | +8 |
| 38 | `websockets` | 243/751 | 388/751 | **413/751** | **55.0%** | 75.2% | +170 | +25 |
| 39 | `html/dom` | 78/259 | 135/258 | **136/258** | **52.7%** | 97.7% | +58 | +1 |
| 40 | `intersection-observer` | 40/164 | 73/164 | **84/164** | **51.2%** | 70.4% | +44 | +11 |
| 41 | `resource-timing` | 28/167 | 57/167 | **82/167** | **49.1%** | 60.3% | +54 | +25 |
| 42 | `html/semantics/interactive-elements` | 20/102 | 40/104 | **49/104** | **47.1%** | 59.1% | +29 | +9 |
| 43 | `domparsing` | 16/97 | 40/97 | **40/97** | **41.2%** | 47.5% | +24 | 0 |
| 44 | `html/semantics/tabular-data` | 13/32 | 13/32 | **13/32** | **40.6%** | 79.8% | 0 | 0 |
| 45 | `cookies` | 9/65 | 26/65 | **26/65** | **40.0%** | 79.0% | +17 | 0 |
| 46 | `css/css-variables` | 20/65 | 23/65 | **23/65** | **35.4%** | 62.2% | +3 | 0 |
| 47 | `subresource-integrity` | 8/39 | 8/39 | **8/39** | **20.5%** | 61.0% | 0 | 0 |

## Reproduce Locally

```bash
# 1. Build Diting v0.15.0 + standalone upstream WPT runner
cargo build --release -p diting-browser --features stealth,screenshot
cargo build --release --manifest-path tools/diting-wpt-runner/Cargo.toml

# 2. Sparse-checkout unmodified official upstream WPT suites
./tools/diting-wpt-runner/checkout_upstream_wpt.sh /tmp/wpt_upstream

# 3. Execute against official Python wptserve
tools/diting-wpt-runner/target/release/diting-wpt-runner \
  --binary ./target/release/diting \
  --upstream-wpt /tmp/wpt_upstream \
  --jobs 8 --recycle-every 80 \
  --out /tmp/wpt_v0150_report
```

Interactive HTML version: [`web/wpt.html`](../../web/wpt.html).
