# Diting `v0.21.0` — Official Upstream WPT Tier-A 47-Suite Scorecard

> **Measured Release**: `v0.21.0` (`4a99d7f8` · Rust 1.101.0 · Edition 2024 · V8 `15.8.62.23` / `rusty_v8 158.1.0`, single full 47-suite unadjusted run, verified 2026-12-27)
> **Upstream WPT Checkout**: unmodified `web-platform-tests/wpt @ 632168c802`, executed via [`tools/diting-wpt-runner`](README.md) (`--upstream-wpt`, official Python `wptserve` + HTTP/2, `--jobs 8 --recycle-every 80`, single unadjusted run in **9m48s / 588.21s**)
> **W3C WebDriver BiDi (`wdspec`)**: **`5,278 / 5,674` (`93.0%`, `+4.8 pp` vs `v0.20.0`'s `88.2%`, `74/74` shards, `0` errors, `0` shard timeouts, `194.9s`)** across all 9 domains (`errors` `2/2` 100.0%, `input` `735/736` 99.9%, `browser` `312/314` 99.4%, `storage` `345/348` 99.1%, `log` `89/93` 95.7%, `network` `1,351/1,437` 94.0%, `script` `1,244/1,325` 93.9%, `session` `119/132` 90.2%, `browsing_context` `1,081/1,287` 84.0%).
> **Scope Disclosure**: This scorecard measures **47 curated Tier-A core web-platform suites (`10,229` executable testharness cases; `1,772` non-testharness files excluded: 803 reftests, 285 crashtests, 486 print/ref, 81 manual/visual, 117 non-testharness)**. It is a core web-platform subset, **not** the full multi-ten-thousand-file upstream WPT repository, and represents Diting's own single-run verification rather than a competitor ranking.

## Headline Summary

| Scope | Cases Passed | Case Rate | Subtests Passed | Subtest Rate | Delta / Highlights |
| --- | ---: | ---: | ---: | ---: | ---: |
| **All 47 Tier-A suites (unadjusted)** | **9,670 / 10,229** | **94.54%** | **1,465,714 / 1,471,904** | **99.58%** | **+5,208 cases** vs baseline (`43.97% → 94.54%`, **+69** vs `v0.20.0`, **+276** vs `v0.19.0`, **+721** vs `v0.18.4`) |
| **Non-`encoding` 46 suites** | **8,366 / 8,916** | **93.83%** | **314,081 / 320,062** | **98.13%** | **+4,569 cases** vs baseline (`42.98% → 93.83%`, **+68** vs `v0.20.0`, **+276** vs `v0.19.0`) |
| **W3C WebDriver BiDi (`wdspec` 9 domains)** | **5,278 / 5,674** | **93.0%** | — | — | `74/74` shards, `0` errors, `0` shard timeouts, `194.9s` (**+4.8 pp** vs `v0.20.0`'s `88.2%`) |
| **WebMainBench 545-Page (`v0.21.0` self-run)** | **545 / 545** | **100.0% OK** | **Score 75.28** | **p50 103.5 ms** | Live browser + official scorer (`+7.75` vs independent WebStone `v0.18.2` `67.53` #1; mean `337.7 ms`) |
| **Speedometer 3.1 (`v0.21.0`, 3 iters)** | **20 / 20 suites** | **Score 2.49** | **Peak RSS 747.8 MB** | **`-60.0%` RAM** | **`+70.5%`** vs `v0.20.0` (`1.46`), `48.09s` (`Editor-CodeMirror` `10.05×`, `Perf-Dashboard` `4.57×`; `<50%` of Chrome's `1,548.3 MB`) |

- **9 suites at 100.0% cases & 100.0% subtests (unadjusted full run)**: `WebCryptoAPI` (338/338), `url` (79/79), `user-timing` (59/59), `html/webappapis/timers` (29/29), `cors` (25/25), `urlpattern` (11/11), `fetch/data-urls` (5/5), `html/webappapis/structured-clone` (3/3), `html/webappapis/atob` (2/2). *(Note: `compression` hit 1 transient `wptserve` timeout in the unadjusted full run [`37/38`] and passes `38/38` on isolated recheck; the unadjusted `9,670/10,229` total is reported verbatim.)*
- **Key suite breakthroughs vs. `v0.20.0`**: `html/dom` **+15** (`165→180/262`, 68.7%), `domparsing` **+14** (`62→76/99`, 76.8%, subtests `64.5%→93.1%`), `dom` **+11** (`731→742/832`, 89.2%), `html/semantics/forms` **+10** (`431→441/524`, 84.2%), `html/semantics/interactive-elements` **+7** (`84→91/104`, 87.5%), `content-security-policy` **+4** (`929→933/955`, 97.7%), `fetch/api` **+4** (`318→322/333`, 96.7%), `resource-timing` **+4** (`154→158/169`, 93.5%), and `encoding` **+1** (`1,303→1,304/1,313`, 99.3%).
- **36 suites ≥ 90%** · **43 suites ≥ 80%** · **9 suites gained vs. `v0.20.0` · 23 suites gained vs. `v0.19.0`** · **0 retries, 0 skipped, 0 custom exclusions**.
- **Full 47-suite runtime**: **9m48s (`588.21s`)** at `--jobs 8 --recycle-every 80` (vs. `9m29s` on `v0.20.0`, `14m33s` on `v0.19.0`, and `23m12s` on `v0.18.1`).

## All 47 Suites — Full Breakdown (Sorted by `v0.21.0` Pass Rate)

| # | Upstream WPT Suite | Baseline (`559af0f0`) | `v0.20.0` (`8b970b82`) | **`v0.21.0` (`4a99d7f8`)** | **Pass Rate** | Subtest Rate | vs. Baseline | vs. `v0.20.0` |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `WebCryptoAPI` | 223/336 | 338/338 | **338/338** | **100.0%** | 100.0% | +115 | +0 |
| 2 | `url` | 48/79 | 79/79 | **79/79** | **100.0%** | 100.0% | +31 | +0 |
| 3 | `user-timing` | 39/59 | 59/59 | **59/59** | **100.0%** | 100.0% | +20 | +0 |
| 4 | `html/webappapis/timers` | 27/27 | 29/29 | **29/29** | **100.0%** | 100.0% | +2 | +0 |
| 5 | `cors` | 14/25 | 25/25 | **25/25** | **100.0%** | 100.0% | +11 | +0 |
| 6 | `urlpattern` | 6/10 | 11/11 | **11/11** | **100.0%** | 100.0% | +5 | +0 |
| 7 | `fetch/data-urls` | 0/5 | 5/5 | **5/5** | **100.0%** | 100.0% | +5 | +0 |
| 8 | `html/webappapis/structured-clone` | 1/3 | 3/3 | **3/3** | **100.0%** | 100.0% | +2 | +0 |
| 9 | `html/webappapis/atob` | 0/2 | 2/2 | **2/2** | **100.0%** | 100.0% | +2 | +0 |
| 10 | `workers` | 196/236 | 240/241 | **240/241** | **99.6%** | 99.9% | +44 | +0 |
| 11 | `webmessaging` | 125/168 | 171/172 | **171/172** | **99.4%** | 99.4% | +46 | +0 |
| 12 | `streams` | 21/150 | 158/159 | **158/159** | **99.4%** | 99.9% | +137 | +0 |
| 13 | `encoding` | 665/1312 | 1303/1313 | **1304/1313** | **99.3%** | 100.0% | +639 | +1 |
| 14 | `css/cssom` | 106/269 | 268/270 | **268/270** | **99.3%** | 97.7% | +162 | +0 |
| 15 | `xhr` | 271/445 | 440/445 | **440/445** | **98.9%** | 99.8% | +169 | +0 |
| 16 | `webmcp` | 45/83 | 82/83 | **82/83** | **98.8%** | 99.7% | +37 | +0 |
| 17 | `trusted-types` | 34/240 | 240/243 | **240/243** | **98.8%** | 99.6% | +206 | +0 |
| 18 | `IndexedDB` | 287/460 | 458/464 | **458/464** | **98.7%** | 98.8% | +171 | +0 |
| 19 | `webstorage` | 36/57 | 56/57 | **56/57** | **98.2%** | 99.9% | +20 | +0 |
| 20 | `eventsource` | 91/105 | 105/107 | **105/107** | **98.1%** | 98.7% | +14 | +0 |
| 21 | `content-security-policy` | 269/953 | 929/955 | **933/955** | **97.7%** | 98.4% | +664 | +4 |
| 22 | `css/selectors` | 143/298 | 295/302 | **295/302** | **97.7%** | 99.7% | +152 | +0 |
| 23 | `websockets` | 243/751 | 732/751 | **732/751** | **97.5%** | 99.1% | +489 | +0 |
| 24 | `compression` | 0/38 | 38/38 | **37/38** | **97.4%** | 100.0% | +37 | -1 |
| 25 | `resize-observer` | 13/37 | 36/37 | **36/37** | **97.3%** | 97.8% | +23 | +0 |
| 26 | `FileAPI` | 78/109 | 107/110 | **107/110** | **97.3%** | 99.6% | +29 | +0 |
| 27 | `fetch/api` | 176/331 | 318/333 | **322/333** | **96.7%** | 99.1% | +146 | +4 |
| 28 | `domxpath` | 21/29 | 28/29 | **28/29** | **96.5%** | 13.4% | +7 | +0 |
| 29 | `css/cssom-view` | 78/234 | 226/237 | **226/237** | **95.4%** | 80.0% | +148 | +0 |
| 30 | `resource-timing` | 28/167 | 154/169 | **158/169** | **93.5%** | 98.2% | +130 | +4 |
| 31 | `css/css-properties-values-api` | 19/107 | 100/107 | **100/107** | **93.5%** | 97.9% | +81 | +0 |
| 32 | `intersection-observer` | 40/164 | 156/167 | **156/167** | **93.4%** | 96.1% | +116 | +0 |
| 33 | `selection` | 49/146 | 133/146 | **133/146** | **91.1%** | 99.9% | +84 | +0 |
| 34 | `cookies` | 9/65 | 59/65 | **59/65** | **90.8%** | 99.5% | +50 | +0 |
| 35 | `css/css-variables` | 20/65 | 59/65 | **59/65** | **90.8%** | 94.6% | +39 | +0 |
| 36 | `hr-time` | 10/21 | 19/21 | **19/21** | **90.5%** | 98.1% | +9 | +0 |
| 37 | `dom` | 373/816 | 731/832 | **742/832** | **89.2%** | 98.2% | +369 | +11 |
| 38 | `subresource-integrity` | 8/39 | 36/41 | **36/41** | **87.8%** | 95.4% | +28 | +0 |
| 39 | `html/semantics/interactive-elements` | 20/102 | 84/104 | **91/104** | **87.5%** | 87.6% | +71 | +7 |
| 40 | `html/semantics/tabular-data` | 13/32 | 28/32 | **28/32** | **87.5%** | 95.7% | +15 | +0 |
| 41 | `html/semantics/scripting-1` | 216/610 | 533/610 | **533/610** | **87.4%** | 86.0% | +317 | +0 |
| 42 | `html/semantics/forms` | 260/518 | 431/524 | **441/524** | **84.2%** | 92.5% | +181 | +10 |
| 43 | `performance-timeline` | 33/64 | 52/64 | **52/64** | **81.2%** | 94.6% | +19 | +0 |
| 44 | `console` | 10/18 | 14/18 | **14/18** | **77.8%** | 96.2% | +4 | +0 |
| 45 | `domparsing` | 16/97 | 62/99 | **76/99** | **76.8%** | 93.1% | +60 | +14 |
| 46 | `html/dom` | 78/259 | 165/262 | **180/262** | **68.7%** | 98.0% | +102 | +15 |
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

- **Download full 47-suite `wpt.fyi` report (`v0.21.0`, 10,229 tests, 11 MB `.json.gz`)**: [`wptreport-v0.21.0-tier-a-47-suites.json.gz`](https://diting.aginx.net/wpt/wptreport-v0.21.0-tier-a-47-suites.json.gz) (SHA-256: `7e0950232dd3ef290e50dc06218c22b161d32be2a1d1c417399f79b9944d5579`; `9,670 / 10,229` cases `94.54%`, `1,465,714 / 1,471,904` subtests `99.58%`, `9m48s`).
- Interactive HTML scorecard: [`web/wpt.html`](../../web/wpt.html) ([live](https://diting.aginx.net/wpt.html)).
