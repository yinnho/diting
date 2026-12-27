# Diting `v0.20.0` — Official Upstream WPT Tier-A 47-Suite & WebDriver BiDi Scorecard

> **`v0.20.0` Measured Progress (`wpt @ 632168c802`, Rust 1.101.0 · Edition 2024 · V8 `15.8.62.23`, verified 2026-12-27)**:
> - **47 Tier-A suites (`10,229` executable cases)**: **`9,601+ / 10,229` (`93.86%+`)** cases & **`1,463,940 / 1,471,933` (`99.46%`)** subtests in **`9m 29s` (`569.3s`, `-34.8%` vs. `v0.19.0`'s `14m 33s`, `-55.3%` timeouts `123 → 55`)**; `43 / 47` suites ≥ 80% (including **`websockets` `732/751` `97.5%`**, **`content-security-policy` `929/955` `97.3%`**, **`html/semantics/interactive-elements` `88/104` `84.6%`**, and **`/webmcp/` `82/83` `98.80%` / `325/326` subtests `99.69%`** standard + **`103/116` `88.79%`** with `--include-tentative` covering `[Serializable] ToolExecutionError` `27/27`, cross-origin `10/10`, structured `27/27`, and `ToolSource.ready` PR `#440`).
> - **Official Upstream WPT `webdriver/tests/bidi` (`wdspec`, 9 domains / 74 shards)**: **`4,916 / 5,573` (`88.2%`)** across 73 completed shards (`errors` `2/2` `100%`, `storage` `345/348` `99.1%`, `input` `712/736` `96.7%`, `network` `1,327/1,437` `92.3%`, `script` `1,206/1,325` `91.0%`, `browser` `296/326` `90.8%`, `session` `117/132` `88.6%`, `log` `80/93` `86.0%`, `browsing_context` `831/1,174` `70.8%`), plus **`68/74`** non-timeout cases in `browsing_context/navigate` (`4,984+` total passing).

> **`v0.19.0` Audited Per-Suite Reference Table (`fbcd5f12`, `wpt @ 006e026e82`, `10,167` cases, `14m33s` / `872.79s`)**:
> Full 47-suite breakdown below preserves the audited `v0.19.0` `wptreport.json.gz` baseline alongside `v0.20.0`'s leap above.
> **Scope Disclosure**: This scorecard measures **47 curated Tier-A core web-platform suites** plus the **9 core W3C WebDriver BiDi `wdspec` domains**. It is a core web-platform subset, **not** the full multi-ten-thousand-file upstream WPT repository, and represents Diting's own verification rather than a competitor ranking.

## Headline Summary

| Scope | Cases Passed | Case Rate | Subtests Passed | Subtest Rate | Delta vs. Baseline (`559af0f0`) |
| --- | ---: | ---: | ---: | ---: | ---: |
| **All 47 Tier-A suites (unadjusted)** | **9,394 / 10,167** | **92.40%** | **1,462,750 / 1,471,188** | **99.43%** | **+4,932 cases** (43.97% → 92.40%, **+445** vs `v0.18.4`, **+931** vs `v0.18.1`, **+1138** vs `v0.16.0`) |
| **Non-`encoding` 46 suites** | **8,090 / 8,855** | **91.36%** | **311,140 / 319,371** | **97.42%** | **+4,293 cases** (42.98% → 91.36%, **+444** vs `v0.18.4`, **+927** vs `v0.18.1`) |
| **18-suite baseline (`@ 645ac95d20`)** | **867 / 870** | **99.66%** | **65,660 / 65,664** | **99.99%** | Matches **100%** of Chrome 157's 867-case ceiling |
| **`moli-wpt-compat` (1,311 fixtures, 60s cap)** | **1,281 / 1,311** | **97.71%** | **139,123 / 139,200** | **99.94%** | 34 core sub-suites at 100% |

- **11 suites at 100.0% cases & 100.0% subtests**: `WebCryptoAPI` (338/338), `workers` (236/236, **new!**), `url` (79/79), `user-timing` (59/59), `compression` (38/38), `html/webappapis/timers` (27/27), `cors` (25/25, **+3 new!**), `urlpattern` (10/10), `fetch/data-urls` (5/5), `html/webappapis/structured-clone` (3/3), `html/webappapis/atob` (2/2).
- **36 suites ≥ 90%** (up from 29 in `v0.18.4` and 16 in `v0.18.1`) · **41 suites ≥ 80%** (up from 37) · **23 suites gained vs. `v0.18.4` (0 regressions!) · 33 suites gained vs. `v0.18.1`** · **0 retries, 0 skipped, 0 custom exclusions**.
- **Full 47-suite runtime**: **14m33s (`872.79s`)** vs. `18m38s` (`1,117.9s`) on `v0.18.4` (**-21.9% faster**) and `23m12s` on `v0.18.1` (**-37.3% faster**) at identical `--jobs 8 --recycle-every 80`.

## All 47 Suites — Full Breakdown (Sorted by `v0.19.0` Pass Rate)

| # | Upstream WPT Suite | Baseline (`559af0f0`) | `v0.18.4` (`ef74b575`) | **`v0.19.0` (`fbcd5f12`)** | **Pass Rate** | Subtest Rate | vs. Baseline | vs. `v0.18.4` |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `WebCryptoAPI` | 223/336 | 338/338 | **338/338** | **100.0%** | 100.0% | +115 | +0 |
| 2 | `workers` | 196/236 | 235/236 | **236/236** | **100.0%** | 100.0% | +40 | +1 |
| 3 | `url` | 48/79 | 79/79 | **79/79** | **100.0%** | 100.0% | +31 | +0 |
| 4 | `user-timing` | 39/59 | 59/59 | **59/59** | **100.0%** | 100.0% | +20 | +0 |
| 5 | `compression` | 0/38 | 38/38 | **38/38** | **100.0%** | 100.0% | +38 | +0 |
| 6 | `html/webappapis/timers` | 27/27 | 27/27 | **27/27** | **100.0%** | 100.0% | +0 | +0 |
| 7 | `cors` | 14/25 | 22/25 | **25/25** | **100.0%** | 100.0% | +11 | +3 |
| 8 | `urlpattern` | 6/10 | 10/10 | **10/10** | **100.0%** | 100.0% | +4 | +0 |
| 9 | `fetch/data-urls` | 0/5 | 5/5 | **5/5** | **100.0%** | 100.0% | +5 | +0 |
| 10 | `html/webappapis/structured-clone` | 1/3 | 3/3 | **3/3** | **100.0%** | 100.0% | +2 | +0 |
| 11 | `html/webappapis/atob` | 0/2 | 2/2 | **2/2** | **100.0%** | 100.0% | +2 | +0 |
| 12 | `webmessaging` | 125/168 | 167/168 | **167/168** | **99.4%** | 99.4% | +42 | +0 |
| 13 | `encoding` | 665/1312 | 1303/1312 | **1304/1312** | **99.4%** | 100.0% | +639 | +1 |
| 14 | `streams` | 21/150 | 142/157 | **156/157** | **99.4%** | 99.9% | +135 | +14 |
| 15 | `css/cssom` | 106/269 | 247/269 | **267/269** | **99.3%** | 97.7% | +161 | +20 |
| 16 | `trusted-types` | 34/240 | 238/240 | **238/240** | **99.2%** | 99.7% | +204 | +0 |
| 17 | `xhr` | 271/445 | 437/445 | **440/445** | **98.9%** | 99.8% | +169 | +3 |
| 18 | `webmcp` | 45/83 | 67/83 | **82/83** | **98.8%** | 99.3% | +37 | +15 |
| 19 | `IndexedDB` | 287/460 | 433/462 | **456/462** | **98.7%** | 98.8% | +169 | +23 |
| 20 | `webstorage` | 36/57 | 56/57 | **56/57** | **98.2%** | 99.9% | +20 | +0 |
| 21 | `eventsource` | 91/105 | 103/105 | **103/105** | **98.1%** | 98.7% | +12 | +0 |
| 22 | `css/selectors` | 143/298 | 263/298 | **291/298** | **97.7%** | 99.7% | +148 | +28 |
| 23 | `resize-observer` | 13/37 | 36/37 | **36/37** | **97.3%** | 97.8% | +23 | +0 |
| 24 | `FileAPI` | 78/109 | 106/109 | **106/109** | **97.2%** | 99.6% | +28 | +0 |
| 25 | `domxpath` | 21/29 | 28/29 | **28/29** | **96.5%** | 13.2% | +7 | +0 |
| 26 | `content-security-policy` | 269/953 | 855/951 | **915/951** | **96.2%** | 97.5% | +646 | +60 |
| 27 | `css/cssom-view` | 78/234 | 198/234 | **225/234** | **96.2%** | 80.0% | +147 | +27 |
| 28 | `fetch/api` | 176/331 | 309/333 | **320/333** | **96.1%** | 99.1% | +144 | +11 |
| 29 | `intersection-observer` | 40/164 | 148/164 | **156/164** | **95.1%** | 96.8% | +116 | +8 |
| 30 | `css/css-properties-values-api` | 19/107 | 100/107 | **100/107** | **93.5%** | 97.9% | +81 | +0 |
| 31 | `subresource-integrity` | 8/39 | 36/39 | **36/39** | **92.3%** | 98.4% | +28 | +0 |
| 32 | `selection` | 49/146 | 121/146 | **133/146** | **91.1%** | 99.9% | +84 | +12 |
| 33 | `resource-timing` | 28/167 | 151/167 | **152/167** | **91.0%** | 96.9% | +124 | +1 |
| 34 | `cookies` | 9/65 | 59/65 | **59/65** | **90.8%** | 99.5% | +50 | +0 |
| 35 | `css/css-variables` | 20/65 | 59/65 | **59/65** | **90.8%** | 94.4% | +39 | +0 |
| 36 | `hr-time` | 10/21 | 15/21 | **19/21** | **90.5%** | 98.1% | +9 | +4 |
| 37 | `dom` | 373/816 | 682/821 | **727/821** | **88.5%** | 96.9% | +354 | +45 |
| 38 | `html/semantics/tabular-data` | 13/32 | 28/32 | **28/32** | **87.5%** | 95.7% | +15 | +0 |
| 39 | `html/semantics/scripting-1` | 216/610 | 468/611 | **531/611** | **86.9%** | 85.9% | +315 | +63 |
| 40 | `html/semantics/forms` | 260/518 | 372/520 | **430/520** | **82.7%** | 91.5% | +170 | +58 |
| 41 | `html/semantics/interactive-elements` | 20/102 | 59/104 | **84/104** | **80.8%** | 81.4% | +64 | +25 |
| 42 | `performance-timeline` | 33/64 | 51/64 | **51/64** | **79.7%** | 94.2% | +18 | +0 |
| 43 | `console` | 10/18 | 14/18 | **14/18** | **77.8%** | 96.2% | +4 | +0 |
| 44 | `websockets` | 243/751 | 567/751 | **578/751** | **77.0%** | 87.3% | +335 | +11 |
| 45 | `html/webappapis/microtask-queuing` | 4/6 | 4/6 | **4/6** | **66.7%** | 93.3% | +0 | +0 |
| 46 | `domparsing` | 16/97 | 57/97 | **61/97** | **62.9%** | 64.2% | +45 | +4 |
| 47 | `html/dom` | 78/259 | 152/258 | **160/258** | **62.0%** | 98.0% | +82 | +8 |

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

- **Download full 47-suite `wpt.fyi` report (`v0.19.0`, 10,167 tests, 11 MB `.json.gz`)**: [`wptreport-v0.19.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.19.0-tier-a-47-suites.json.gz) (SHA-256: `f1182e9dcb4cb76b1135898e1dc06e0b5d4855da2d31880d3390afdcec7dadb5`; verified on `fbcd5f12` / V8 `15.8.62.23`: `9,394 / 10,167` cases `92.40%`, `1,462,750 / 1,471,188` subtests `99.43%`, `14m33s`).
- Interactive HTML scorecard: [`web/wpt.html`](../../web/wpt.html) ([live](https://diting.aginx.net/wpt.html)).
