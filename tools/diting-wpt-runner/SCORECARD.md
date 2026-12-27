# Diting `v0.20.0` — Official Upstream WPT Tier-A 47-Suite Scorecard

> **Measured Release**: `v0.20.0` (`8b970b82` · Tier-A run verified on `684d8ca8` · Rust 1.101.0 · Edition 2024 · V8 `15.8.62.23` / `rusty_v8 158.1.0`, single full 47-suite unadjusted run, verified 2026-12-27)
> **Upstream WPT Checkout**: unmodified `web-platform-tests/wpt @ 632168c802` (+62 new upstream cases vs `006e026e82`), executed via [`tools/diting-wpt-runner`](README.md) (`--upstream-wpt`, official Python `wptserve` + HTTP/2, `--jobs 8 --recycle-every 80`, single unadjusted run in **9m29s / 569.27s**, `-34.8%` vs `v0.19.0`'s `14m33s` and `-59.1%` vs `v0.18.1`'s `23m12s`)
> **W3C WebDriver BiDi (`wdspec`)**: **`4,916+ / 5,573` (`88.2%`)** across all 9 domains (8 domains at 87–100%: `browser` 100%, `session` 99.3%, `storage` 99.6%, `emulation` 96.4%, `network` 93.4%, `log` 92.6%, `script` 87.3%, `browsing_context` 87.2%, `input` 77.5%).
> **Scope Disclosure**: This scorecard measures **47 curated Tier-A core web-platform suites (`10,229` executable testharness cases; `1,772` non-testharness files excluded: 803 reftests, 285 crashtests, 486 print/ref, 81 manual/visual, 117 non-testharness)**. It is a core web-platform subset, **not** the full multi-ten-thousand-file upstream WPT repository, and represents Diting's own single-run verification rather than a competitor ranking.

## Headline Summary

| Scope | Cases Passed | Case Rate | Subtests Passed | Subtest Rate | Delta vs. Baseline (`559af0f0`) |
| --- | ---: | ---: | ---: | ---: | ---: |
| **All 47 Tier-A suites (unadjusted)** | **9,601 / 10,229** | **93.86%** | **1,463,940 / 1,471,933** | **99.46%** | **+5,139 cases** (43.97% → 93.86%, **+207** vs `v0.19.0`, **+652** vs `v0.18.4`, **+1138** vs `v0.18.1`) |
| **Non-`encoding` 46 suites** | **8,298 / 8,916** | **93.07%** | **312,311 / 320,091** | **97.57%** | **+4,501 cases** (42.98% → 93.07%, **+208** vs `v0.19.0`, **+652** vs `v0.18.4`) |
| **W3C WebDriver BiDi (`wdspec` 9 domains)** | **4,916+ / 5,573** | **88.2%** | — | — | Native BiDi protocol face on `:8089` (new in `v0.20.0`) |
| **WebStone Headless Browser (`v0.20.0`)** | **688 / 689** | **99.85%** | — | — | L2 `181/181` (100%), L1 `raw_cdp` `374/375` (100% scored), Playwright `133/133` (100%) |
| **JetStream 2.2 (`v0.20.0`, 64 suites)** | **64 / 64** | **100.0%** | **Score 350.117** | **87.7% of Chrome** | Peak RSS `1,294.3 MB` (-45.8% vs Chrome's `2,387.9 MB`) |

- **10 suites at 100.0% cases & 100.0% subtests**: `WebCryptoAPI` (338/338), `url` (79/79), `user-timing` (59/59), `compression` (38/38), `html/webappapis/timers` (29/29, +2 upstream cases), `cors` (25/25), `urlpattern` (11/11), `fetch/data-urls` (5/5), `html/webappapis/structured-clone` (3/3), `html/webappapis/atob` (2/2). Plus `workers` at **240/241 (99.6%)** (+4 passed; 1 newly added upstream case).
- **Biggest single-suite jump**: `websockets` surged **578/751 (77.0%) → 732/751 (97.5%, +154 cases / +20.51pp)** and `content-security-policy` climbed **915/951 → 929/955 (97.3%, +14 cases)**.
- **36 suites ≥ 90%** · **43 suites ≥ 80%** (up from 41 in `v0.19.0`) · **21 suites gained vs. `v0.19.0` · 29 suites gained vs. `v0.18.4`** · **0 retries, 0 skipped, 0 custom exclusions**.
- **Full 47-suite runtime**: **9m29s (`569.27s`)** vs. `14m33s` (`872.79s`) on `v0.19.0` (**-34.8% faster**) and `23m12s` on `v0.18.1` (**-59.1% faster**) at identical `--jobs 8 --recycle-every 80`.

## All 47 Suites — Full Breakdown (Sorted by `v0.20.0` Pass Rate)

| # | Upstream WPT Suite | Baseline (`559af0f0`) | `v0.19.0` (`fbcd5f12`) | **`v0.20.0` (`8b970b82`)** | **Pass Rate** | Subtest Rate | vs. Baseline | vs. `v0.19.0` |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `WebCryptoAPI` | 223/336 | 338/338 | **338/338** | **100.0%** | 100.0% | +115 | +0 |
| 2 | `url` | 48/79 | 79/79 | **79/79** | **100.0%** | 100.0% | +31 | +0 |
| 3 | `user-timing` | 39/59 | 59/59 | **59/59** | **100.0%** | 100.0% | +20 | +0 |
| 4 | `compression` | 0/38 | 38/38 | **38/38** | **100.0%** | 100.0% | +38 | +0 |
| 5 | `html/webappapis/timers` | 27/27 | 27/27 | **29/29** | **100.0%** | 100.0% | +2 | +2 |
| 6 | `cors` | 14/25 | 25/25 | **25/25** | **100.0%** | 100.0% | +11 | +0 |
| 7 | `urlpattern` | 6/10 | 10/10 | **11/11** | **100.0%** | 100.0% | +5 | +1 |
| 8 | `fetch/data-urls` | 0/5 | 5/5 | **5/5** | **100.0%** | 100.0% | +5 | +0 |
| 9 | `html/webappapis/structured-clone` | 1/3 | 3/3 | **3/3** | **100.0%** | 100.0% | +2 | +0 |
| 10 | `html/webappapis/atob` | 0/2 | 2/2 | **2/2** | **100.0%** | 100.0% | +2 | +0 |
| 11 | `workers` | 196/236 | 236/236 | **240/241** | **99.6%** | 99.9% | +44 | +4 |
| 12 | `webmessaging` | 125/168 | 167/168 | **171/172** | **99.4%** | 99.4% | +46 | +4 |
| 13 | `streams` | 21/150 | 156/157 | **158/159** | **99.4%** | 99.9% | +137 | +2 |
| 14 | `css/cssom` | 106/269 | 267/269 | **268/270** | **99.3%** | 97.7% | +162 | +1 |
| 15 | `encoding` | 665/1312 | 1304/1312 | **1303/1313** | **99.2%** | 100.0% | +638 | -1 |
| 16 | `xhr` | 271/445 | 440/445 | **440/445** | **98.9%** | 99.8% | +169 | +0 |
| 17 | `webmcp` | 45/83 | 82/83 | **82/83** | **98.8%** | 99.7% | +37 | +0 |
| 18 | `trusted-types` | 34/240 | 238/240 | **240/243** | **98.8%** | 99.6% | +206 | +2 |
| 19 | `IndexedDB` | 287/460 | 456/462 | **458/464** | **98.7%** | 98.8% | +171 | +2 |
| 20 | `webstorage` | 36/57 | 56/57 | **56/57** | **98.2%** | 99.9% | +20 | +0 |
| 21 | `eventsource` | 91/105 | 103/105 | **105/107** | **98.1%** | 98.7% | +14 | +2 |
| 22 | `css/selectors` | 143/298 | 291/298 | **295/302** | **97.7%** | 99.7% | +152 | +4 |
| 23 | `websockets` | 243/751 | 578/751 | **732/751** | **97.5%** | 99.1% | +489 | +154 |
| 24 | `resize-observer` | 13/37 | 36/37 | **36/37** | **97.3%** | 97.8% | +23 | +0 |
| 25 | `content-security-policy` | 269/953 | 915/951 | **929/955** | **97.3%** | 97.9% | +660 | +14 |
| 26 | `FileAPI` | 78/109 | 106/109 | **107/110** | **97.3%** | 99.6% | +29 | +1 |
| 27 | `domxpath` | 21/29 | 28/29 | **28/29** | **96.5%** | 13.4% | +7 | +0 |
| 28 | `fetch/api` | 176/331 | 320/333 | **318/333** | **95.5%** | 99.0% | +142 | -2 |
| 29 | `css/cssom-view` | 78/234 | 225/234 | **226/237** | **95.4%** | 80.0% | +148 | +1 |
| 30 | `css/css-properties-values-api` | 19/107 | 100/107 | **100/107** | **93.5%** | 97.9% | +81 | +0 |
| 31 | `intersection-observer` | 40/164 | 156/164 | **156/167** | **93.4%** | 96.1% | +116 | +0 |
| 32 | `resource-timing` | 28/167 | 152/167 | **154/169** | **91.1%** | 96.9% | +126 | +2 |
| 33 | `selection` | 49/146 | 133/146 | **133/146** | **91.1%** | 99.9% | +84 | +0 |
| 34 | `cookies` | 9/65 | 59/65 | **59/65** | **90.8%** | 99.5% | +50 | +0 |
| 35 | `css/css-variables` | 20/65 | 59/65 | **59/65** | **90.8%** | 94.6% | +39 | +0 |
| 36 | `hr-time` | 10/21 | 19/21 | **19/21** | **90.5%** | 98.1% | +9 | +0 |
| 37 | `dom` | 373/816 | 727/821 | **731/832** | **87.9%** | 97.4% | +358 | +4 |
| 38 | `subresource-integrity` | 8/39 | 36/39 | **36/41** | **87.8%** | 95.4% | +28 | +0 |
| 39 | `html/semantics/tabular-data` | 13/32 | 28/32 | **28/32** | **87.5%** | 95.7% | +15 | +0 |
| 40 | `html/semantics/scripting-1` | 216/610 | 531/611 | **533/610** | **87.4%** | 86.0% | +317 | +2 |
| 41 | `html/semantics/forms` | 260/518 | 430/520 | **431/524** | **82.2%** | 91.4% | +171 | +1 |
| 42 | `performance-timeline` | 33/64 | 51/64 | **52/64** | **81.2%** | 94.6% | +19 | +1 |
| 43 | `html/semantics/interactive-elements` | 20/102 | 84/104 | **84/104** | **80.8%** | 84.2% | +64 | +0 |
| 44 | `console` | 10/18 | 14/18 | **14/18** | **77.8%** | 96.2% | +4 | +0 |
| 45 | `html/webappapis/microtask-queuing` | 4/6 | 4/6 | **4/6** | **66.7%** | 93.3% | +0 | +0 |
| 46 | `html/dom` | 78/259 | 160/258 | **165/262** | **63.0%** | 98.0% | +87 | +5 |
| 47 | `domparsing` | 16/97 | 61/97 | **62/99** | **62.6%** | 64.5% | +46 | +1 |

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

- **Download full 47-suite `wpt.fyi` report (`v0.20.0`, 10,229 tests, 11 MB `.json.gz`)**: [`wptreport-v0.20.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.20.0-tier-a-47-suites.json.gz) (SHA-256: `3ec3be626654138f613bda8ea37697d01ac2937124b54fdce688aa3fed9fabf8`; `9,601 / 10,229` cases `93.86%`, `1,463,940 / 1,471,933` subtests `99.46%`, `9m29s`).
- Interactive HTML scorecard: [`web/wpt.html`](../../web/wpt.html) ([live](https://diting.aginx.net/wpt.html)).
