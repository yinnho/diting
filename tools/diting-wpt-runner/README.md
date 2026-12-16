# `diting-wpt-runner`

Standalone out-of-process CDP runner for evaluating `diting` against both:
1. **Official upstream `web-platform-tests/wpt` (`--upstream-wpt`)** — directly discovers and executes unmodified upstream WPT suites (`.html`, `.htm`, `.xhtml`, `.svg`, `.any.js`, `.window.js`, `.worker.js`, `// META: global/variant/timeout/script`, `<meta name="variant">`), launching official Python `wptserve` (`start_wptserve.py`) with zero `/etc/hosts` or checkout modifications (or falling back to a built-in Rust HTTP/HTTPS Axum server), and reporting both **Case Pass Rate** and **Subtest Pass Rate**.
2. **`moli-wpt-compat` 1,311-case fixture corpus (`--fixtures-dir`)** — legacy compatibility regression mode.

## Verified `v0.15.0` Baselines

- **Official upstream `web-platform-tests` Tier-A 47-suite core pack (`@ 006e026e82`, `10,167` executable testharness cases — curated 47-suite subset, not the full upstream WPT)**: **7,359 / 10,167 cases (72.38%)** and **1,429,688 / 1,462,366 subtests (97.77%)** in a single `v0.15.0` run (non-`encoding` 46 suites: **6,079 / 8,855 = 68.65%**, subtests **279,465 / 311,961 = 89.58%**; 5 suites at 100%, 11 suites ≥ 90%, 19 suites ≥ 80%).
- **Official upstream `web-platform-tests` 18-suite core baseline (`@ 645ac95d20`)**: **867 / 870 cases (99.66%)** and **65,660 / 65,664 subtests (99.99%)** — matching **100.00% of real Chrome 157's 867-case ceiling** — with **17 / 18 suites at 100.00% cases and 100.00% subtests** (`WebCryptoAPI` 183/183, `html/semantics/forms` 118/118, `dom` 80/80, `webmcp` 69/69, `fetch/api` 58/58, `FileAPI` 49/49, `url` 34/34, `xhr` 28/28, `html/webappapis/timers` 20/20, `webstorage` 18/18, `webmessaging` 12/12, `hr-time` 11/11, `html/semantics/scripting-1` 6/6, `css/css-properties-values-api` 4/4, `intersection-observer` 3/3, `content-security-policy` 1/1, `resource-timing` 1/1; `workers` 172/175, with `Worker_terminate_event_queue.htm` passing).
- **`moli-wpt-compat` (1,311 cases, 60s cap)**: **1,281 / 1,311 cases (97.71%)** and **139,123 / 139,200 subtests (99.94%)**.

## 1. Run Official Upstream `web-platform-tests/wpt`

Sparse-checkout the core Web Platform suites + `wptserve` (~150 MB instead of ~3.5 GB full clone):

```sh
./tools/diting-wpt-runner/checkout_upstream_wpt.sh /path/to/web-platform-tests
```

Build and run all discovered core suites (or filter with `--upstream-suites` / `--filter` / `--max-per-suite`):

```sh
CARGO_TARGET_DIR=/tmp/diting_wpt_runner_target cargo build --offline --release \
  --manifest-path tools/diting-wpt-runner/Cargo.toml

/tmp/diting_wpt_runner_target/release/diting-wpt-runner \
  --binary ./target/release/diting \
  --upstream-wpt /path/to/web-platform-tests \
  --jobs 8 \
  --recycle-every 80 \
  --out /tmp/wpt_upstream_report
```

## 2. Run `moli-wpt-compat` (1,311 Cases)

```sh
/tmp/diting_wpt_runner_target/release/diting-wpt-runner \
  --binary ./target/release/diting \
  --fixtures-dir /path/to/moli-wpt-compat/fixtures/wpt \
  --hard-timeout-cap-ms 60000 \
  --jobs 8 \
  --recycle-every 80 \
  --out /tmp/wpt_compat_out
```

## Attribution

- `src/upstream.rs`, `start_wptserve.py`, `checkout_upstream_wpt.sh`: Official upstream `web-platform-tests/wpt` discovery, `wptserve` zero-mutation harness bridge, native Rust fallback server, and subtest accounting.
- `src/main.rs`: Diting CDP worker pool, browser-context lifecycle, `wait_until` readiness gating, and `Input.dispatchDragEvent` file/directory payload driver.
- `src/{lib,manifest,meta,report,runner,server}.rs`: Adapted from `moli-wpt-compat` (dual-licensed under Apache-2.0 OR MIT; Copyright 2026 Moli contributors) for standalone external-fixture execution against `diting_html5ever`.
