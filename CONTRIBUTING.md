# Contributing to Diting

Thanks for your interest in contributing to **Diting**!

## Product scope

Diting's engine is an **engine-first, local/self-hosted, single-binary Rust + V8
information engine** for AI agents (zero Chromium, zero Docker).

- Contributions that improve web-platform conformance (upstream WPT), V8/Worker
  isolation, DOM/CSS/layout performance, CDP/Playwright parity, native WebMCP,
  content extraction, security hardening, or cross-platform build reliability are
  very welcome.
- The paid cloud browser (API keys, prepaid billing, per-key concurrency and
  memory caps) is a separate door outside this binary. Pull requests that add
  API-key checks, balances, invoices, a hosted session fleet, managed proxy
  services, or a public site-specific flow marketplace to the engine are out
  of scope (see `ARCHITECTURE.md` §1.1).

## Building from source

Requires **Rust 1.101.0+ · Edition 2024** (all 15 house crates inherit `edition = "2024"`, `rust-version = "1.101"`, and Cargo `resolver = "3"`, pinned in `rust-toolchain.toml`).

The runnable engine binary is the **`diting-browser`** crate (not `-p diting`,
which is the facade library):

```bash
cargo build --release -p diting-browser --features stealth,screenshot
DITING_BIND=127.0.0.1:8089 ./target/release/diting
curl -sS http://127.0.0.1:8089/health
```

> **Note:** Always include `--features screenshot` when running workspace tests
> — several CSS/layout/computed-style tests depend on it.

## Required local gates

Every Rust/Cargo PR must pass all six local gates plus workspace tests and
Clippy (`-D warnings` on `stealth,screenshot`, all targets) before merge:

```bash
./scripts/gate_fmt.sh
python3 scripts/audit_layers.py
python3 scripts/gate_borrow.py
python3 scripts/gate_realm.py
tools/webplatform/check_fresh.sh
python3 scripts/check_assets.py
cargo test --workspace --features screenshot
cargo clippy --workspace --all-targets --features stealth,screenshot -- -D warnings
```

Key repository conventions:

- Keep formatting-only changes in their own commit, separate from feature or bug
  fixes.
- If `scripts/audit_layers.py` fails on a grandfathered file size ratchet, split
  code out into focused modules rather than raising the ratchet threshold.
- Keep `RefCell` borrows strictly scoped — do not hold a `Ref`/`RefMut` guard
  across an `if let`, `match`, or `for` head that re-borrows inside the block
  (`scripts/gate_borrow.py` catches this statically).
- If you add or update tracked large assets, update the ledger verified by
  `scripts/check_assets.py`.

## Running WPT and benchmarks

- **Official upstream WPT runner**: see
  [`tools/diting-wpt-runner/README.md`](tools/diting-wpt-runner/README.md) and
  the live 47-suite scorecard in
  [`tools/diting-wpt-runner/SCORECARD.md`](tools/diting-wpt-runner/SCORECARD.md).
- **AI Agent 4-Metric E2E suite (runs in <5s)**:
  `node bench/agent-e2e/run_agent_bench.mjs --suite core`

## Reporting bugs & security issues

- For bugs, site/WPT compatibility gaps, or feature ideas, please use the
  repository [issue templates](https://github.com/yinnho/diting/issues/new/choose).
- For suspected security vulnerabilities, please follow [`SECURITY.md`](SECURITY.md)
  and use GitHub private vulnerability reporting instead of opening a public
  issue.
