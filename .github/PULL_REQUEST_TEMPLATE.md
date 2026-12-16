## Summary

<!-- What does this PR change and why? -->

## Verification

- [ ] `./scripts/gate_fmt.sh`
- [ ] `python3 scripts/audit_layers.py`
- [ ] `python3 scripts/gate_borrow.py`
- [ ] `tools/webplatform/check_fresh.sh`
- [ ] `python3 scripts/check_assets.py`
- [ ] `cargo test --workspace --features screenshot` (if Rust code changed)
- [ ] `cargo clippy --workspace --all-targets --features stealth,screenshot -- -D warnings` (if Rust code changed)

## Notes / Caveats

<!-- Any scope limits, WPT deltas, or follow-up items -->
