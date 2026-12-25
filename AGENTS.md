# Diting agent instructions

## Product strategy guardrail

The owner-approved strategy (2026-12-25) is two layers. The engine stays
engine-first, local/self-hosted, and single-binary: do not add API-key checks,
balances, invoices, a hosted session fleet, a managed proxy business, or a
public flow marketplace to the browser binary. A paid cloud-browser door
outside the binary is approved: an API key is the billing account, usage is
prepaid, that key's sessions are killed at zero balance, and each key has a
concurrency cap and a memory cap. Managed residential proxies and a public
catalog of site-specific flows stay out of both layers. Flows are private,
agent-generated user assets. The binding text is `ARCHITECTURE.md` §1.1.

## Gate contract (#64)

Every Rust/Cargo change passes all five local gates before commit. CI runs
the same jobs — a red `CI` check on main is a breakage, not noise (the
`Plugin Security Scan` check that also appears next to commits is a separate
scan job, not CI; don't read it as green).

```sh
./scripts/gate_fmt.sh             # fmt over house crates; vendored trees keep upstream shape
python3 scripts/audit_layers.py   # layering R1-R3 + god-file ratchet (grandfathered files only shrink)
python3 scripts/gate_borrow.py    # RefCell guard in an `if let` / `match` / `for` head, re-borrowed in the block
python3 scripts/gate_realm.py     # cross-realm proxy marking, PropertyCallbackArguments realm switch, fast-path fallback
tools/webplatform/check_fresh.sh  # generated JS must equal what the checked-in generators emit
python3 scripts/check_assets.py   # tracked large-file ownership/size ledger; unknown or growing assets fail
cargo test --workspace --features screenshot   # if the rusty_v8 fetch stalls, point RUSTY_V8_ARCHIVE at a local copy
# (the feature is load-bearing, not optional: many css/css_anim/css_computed tests
# fail without it, so a bare `cargo test -p diting_js --lib` shows fake failures)
```

- Format changes go in their own commit, never mixed into a feature batch.
- A god-file ratchet failure is fixed by splitting code out, never by
  raising the recorded count.
- Push target is the `diting` remote (`origin` is the retired repo).
- Clippy runs at `-D warnings` over the whole workspace (stealth,screenshot
  face, all targets): a new warning fails CI, fix it or scope an `#[allow]`
  with a reason at the site. Vendored crates carry `#![allow(clippy::all)]`
  at their root instead — upstream byte-shape wins (#64).

## Engine binary build target

The runnable engine binary is crate `diting-browser` (`cargo build -p diting-browser`
or plain `cargo build`), NOT `-p diting` — `crates/diting` is the facade library
and builds fine while never updating `target/debug/diting` / `target/release/diting`.
A stale binary answers probes with correct-looking behaviour (migrations are
behaviour-preserving), so freshness must be proven by capability, not behaviour:
check a recently added op exists (`typeof _OPS.op_<name>`) before trusting any
engine measurement. The bind address is the `DITING_BIND` env var; there is no
`--port` flag.
