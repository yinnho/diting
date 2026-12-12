# `diting-wpt-runner`

Standalone out-of-process CDP runner for evaluating `diting` against the `moli-wpt-compat` WPT fixture corpus without linking test-server dependencies into the main browser workspace.

## Build & Run

```sh
CARGO_TARGET_DIR=/tmp/diting_target cargo build --offline --release \
  --manifest-path tools/diting-wpt-runner/Cargo.toml

/tmp/diting_target/release/diting-wpt-runner \
  --binary /tmp/diting_target/release/diting \
  --fixtures-dir /tmp/moli_tests/moli_repo/moli-wpt-compat/fixtures/wpt \
  --out /tmp/wpt_out \
  --jobs 4 \
  --recycle-every 50
```

If `--fixtures-dir` (or `DITING_WPT_FIXTURES_DIR`) is omitted, the runner auto-discovers `/tmp/moli_tests/moli_repo/moli-wpt-compat/fixtures/wpt`, `/tmp/diting_wpt_runner/fixtures/wpt`, or an ancestor `fixtures/wpt` checkout, supporting either `manifest.json`/`expected.json` or `manifest.toml`/`expected.toml`.

## Attribution

- `src/main.rs`: Diting CDP worker pool, browser-context lifecycle, `wait_until` readiness gating, and `Input.dispatchDragEvent` file/directory payload driver.
- `src/{lib,manifest,meta,report,runner,server}.rs`: Adapted from `moli-wpt-compat` (dual-licensed under Apache-2.0 OR MIT; Copyright 2026 Moli contributors) for standalone external-fixture execution against `diting_html5ever`.
