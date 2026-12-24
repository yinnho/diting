# Diting `v0.18.4` — Official Upstream WPT Tier-A 47-Suite Scorecard

> **Measured Commit**: `ef74b575` (single full 47-suite unadjusted run, verified 2026-12-24; shipped in `v0.18.4`)
> **Upstream WPT Checkout**: unmodified `web-platform-tests/wpt @ 006e026e82`, executed via [`tools/diting-wpt-runner`](README.md) (`--upstream-wpt`, official Python `wptserve` + HTTP/2, `--jobs 8 --recycle-every 80`, `DITING_NO_PLUGINS=1`, single unadjusted run in **18m38s / 1117.90s**, `-19.7%` vs `v0.18.1`'s `23m12s`)
> **Scope Disclosure**: This scorecard measures **47 curated Tier-A core web-platform suites (`10,167` executable testharness cases; `1,757` non-testharness files excluded: 801 reftests, 273 crashtests, 485 print/ref, 81 manual/visual, 117 non-testharness)**. It is a core web-platform subset, **not** the full multi-ten-thousand-file upstream WPT repository, and represents Diting's own single-run verification rather than a competitor ranking.

## Headline Summary

| Scope | Cases Passed | Case Rate | Subtests Passed | Subtest Rate | Delta vs. Baseline (`559af0f0`) |
| --- | ---: | ---: | ---: | ---: | ---: |
| **All 47 Tier-A suites (unadjusted)** | **8,949 / 10,167** | **88.02%** | **1,459,500 / 1,469,277** | **99.33%** | **+4,487 cases** (43.97% → 88.02%, **+486** vs `v0.18.1`, **+824** vs `v0.18.0`, **+693** vs `v0.16.0`) |
| **Non-`encoding` 46 suites** | **7,646 / 8,855** | **86.35%** | **307,831 / 317,460** | **96.97%** | **+3,849 cases** (42.98% → 86.35%, **+483** vs `v0.18.1`, **+684** vs `v0.16.0`) |
| **18-suite baseline (`@ 645ac95d20`)** | **867 / 870** | **99.66%** | **65,660 / 65,664** | **99.99%** | Matches **100%** of Chrome 157's 867-case ceiling |
| **`moli-wpt-compat` (1,311 fixtures, 60s cap)** | **1,281 / 1,311** | **97.71%** | **139,123 / 139,200** | **99.94%** | 34 core sub-suites at 100% |

- **9 suites at 100.0% cases & 100.0% subtests**: `WebCryptoAPI` (338/338), `url` (79/79, **+23 new!**), `user-timing` (59/59), `compression` (38/38), `html/webappapis/timers` (27/27), `urlpattern` (10/10), `fetch/data-urls` (5/5), `html/webappapis/structured-clone` (3/3), `html/webappapis/atob` (2/2).
- **29 suites ≥ 90%** (up from 16 in `v0.18.1`) · **37 suites ≥ 80%** (up from 29) · **27 suites gained vs. `v0.18.1` · 35 suites gained vs. `v0.18.0`** · **0 retries, 0 skipped, 0 custom exclusions**.
- **Full 47-suite runtime**: **18m38s (`1117.90s`)** vs. `23m12s` (`1,392.5s`) on `v0.18.1` (**-19.7% faster** at identical `--jobs 8 --recycle-every 80`).

## All 47 Suites — Full Breakdown (Sorted by `v0.18.4` Pass Rate)

| # | Upstream WPT Suite | Baseline (`559af0f0`) | `v0.18.1` (`ebf2d8cb`) | **`v0.18.4` (`ef74b575`)** | **Pass Rate** | Subtest Rate | vs. Baseline | vs. `v0.18.1` |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `WebCryptoAPI` | 223/336 | 338/338 | **338/338** | **100.0%** | 100.0% | +115 | +0 |
| 2 | `url` | 48/79 | 56/79 | **79/79** | **100.0%** | 100.0% | +31 | +23 |
| 3 | `user-timing` | 39/59 | 59/59 | **59/59** | **100.0%** | 100.0% | +20 | +0 |
| 4 | `compression` | 0/38 | 38/38 | **38/38** | **100.0%** | 100.0% | +38 | +0 |
| 5 | `html/webappapis/timers` | 27/27 | 27/27 | **27/27** | **100.0%** | 100.0% | +0 | +0 |
| 6 | `urlpattern` | 6/10 | 10/10 | **10/10** | **100.0%** | 100.0% | +4 | +0 |
| 7 | `fetch/data-urls` | 0/5 | 5/5 | **5/5** | **100.0%** | 100.0% | +5 | +0 |
| 8 | `html/webappapis/structured-clone` | 1/3 | 3/3 | **3/3** | **100.0%** | 100.0% | +2 | +0 |
| 9 | `html/webappapis/atob` | 0/2 | 2/2 | **2/2** | **100.0%** | 100.0% | +2 | +0 |
| 10 | `workers` | 196/236 | 212/236 | **235/236** | **99.6%** | 99.8% | +39 | +23 |
| 11 | `webmessaging` | 125/168 | 155/168 | **167/168** | **99.4%** | 99.4% | +42 | +12 |
| 12 | `encoding` | 665/1312 | 1300/1312 | **1303/1312** | **99.3%** | 100.0% | +638 | +3 |
| 13 | `trusted-types` | 34/240 | 211/240 | **238/240** | **99.2%** | 99.6% | +204 | +27 |
| 14 | `webstorage` | 36/57 | 48/57 | **56/57** | **98.2%** | 99.9% | +20 | +8 |
| 15 | `xhr` | 271/445 | 408/445 | **437/445** | **98.2%** | 99.0% | +166 | +29 |
| 16 | `eventsource` | 91/105 | 103/105 | **103/105** | **98.1%** | 98.7% | +12 | +0 |
| 17 | `resize-observer` | 13/37 | 24/37 | **36/37** | **97.3%** | 97.8% | +23 | +12 |
| 18 | `FileAPI` | 78/109 | 93/109 | **106/109** | **97.2%** | 99.6% | +28 | +13 |
| 19 | `domxpath` | 21/29 | 28/29 | **28/29** | **96.5%** | 13.2% | +7 | +0 |
| 20 | `IndexedDB` | 287/460 | 428/462 | **433/462** | **93.7%** | 97.5% | +146 | +5 |
| 21 | `css/css-properties-values-api` | 19/107 | 75/107 | **100/107** | **93.5%** | 97.9% | +81 | +25 |
| 22 | `fetch/api` | 176/331 | 280/333 | **309/333** | **92.8%** | 97.1% | +133 | +29 |
| 23 | `subresource-integrity` | 8/39 | 36/39 | **36/39** | **92.3%** | 98.4% | +28 | +0 |
| 24 | `css/cssom` | 106/269 | 204/269 | **247/269** | **91.8%** | 90.8% | +141 | +43 |
| 25 | `cookies` | 9/65 | 41/65 | **59/65** | **90.8%** | 94.3% | +50 | +18 |
| 26 | `css/css-variables` | 20/65 | 37/65 | **59/65** | **90.8%** | 94.6% | +39 | +22 |
| 27 | `streams` | 21/150 | 141/157 | **142/157** | **90.5%** | 96.6% | +121 | +1 |
| 28 | `resource-timing` | 28/167 | 107/167 | **151/167** | **90.4%** | 96.9% | +123 | +44 |
| 29 | `intersection-observer` | 40/164 | 115/164 | **148/164** | **90.2%** | 94.4% | +108 | +33 |
| 30 | `content-security-policy` | 269/953 | 809/951 | **855/951** | **89.9%** | 94.9% | +586 | +46 |
| 31 | `css/selectors` | 143/298 | 248/298 | **263/298** | **88.3%** | 98.0% | +120 | +15 |
| 32 | `cors` | 14/25 | 23/25 | **22/25** | **88.0%** | 98.3% | +8 | -1 |
| 33 | `html/semantics/tabular-data` | 13/32 | 28/32 | **28/32** | **87.5%** | 95.7% | +15 | +0 |
| 34 | `css/cssom-view` | 78/234 | 149/234 | **198/234** | **84.6%** | 78.1% | +120 | +49 |
| 35 | `dom` | 373/816 | 684/821 | **682/821** | **83.1%** | 97.6% | +309 | -2 |
| 36 | `selection` | 49/146 | 118/146 | **121/146** | **82.9%** | 99.7% | +72 | +3 |
| 37 | `webmcp` | 45/83 | 71/83 | **67/83** | **80.7%** | 91.8% | +22 | -4 |
| 38 | `performance-timeline` | 33/64 | 50/64 | **51/64** | **79.7%** | 94.2% | +18 | +1 |
| 39 | `console` | 10/18 | 14/18 | **14/18** | **77.8%** | 96.2% | +4 | +0 |
| 40 | `html/semantics/scripting-1` | 216/610 | 461/611 | **468/611** | **76.6%** | 75.5% | +252 | +7 |
| 41 | `websockets` | 243/751 | 565/751 | **567/751** | **75.5%** | 86.8% | +324 | +2 |
| 42 | `html/semantics/forms` | 260/518 | 371/520 | **372/520** | **71.5%** | 87.3% | +112 | +1 |
| 43 | `hr-time` | 10/21 | 17/21 | **15/21** | **71.4%** | 91.4% | +5 | -2 |
| 44 | `html/webappapis/microtask-queuing` | 4/6 | 4/6 | **4/6** | **66.7%** | 93.3% | +0 | +0 |
| 45 | `html/dom` | 78/259 | 148/258 | **152/258** | **58.9%** | 98.0% | +74 | +4 |
| 46 | `domparsing` | 16/97 | 59/97 | **57/97** | **58.8%** | 63.7% | +41 | -2 |
| 47 | `html/semantics/interactive-elements` | 20/102 | 60/104 | **59/104** | **56.7%** | 62.1% | +39 | -1 |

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

- **Download full 47-suite `wpt.fyi` report (`v0.18.4`, 10,167 tests, 11 MB `.json.gz`)**: [`wptreport-v0.18.4-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.18.4-tier-a-47-suites.json.gz) (SHA-256: `9066124024bce07a435c10d5e51ff2da2f4e33ed1dd89d2a0ffae3bb46841154`; verified on the released `v0.18.4` binary: `8,950 / 10,167` cases `88.03%`, `1,459,449 / 1,469,268` subtests `99.33%`).
- Interactive HTML scorecard: [`web/wpt.html`](../../web/wpt.html) ([live](https://diting.aginx.net/wpt.html)).
