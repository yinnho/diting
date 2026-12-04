#!/usr/bin/env python3
"""Offline gate: every full Chrome version the engine can claim must be a version Google
actually published (Chrome for Testing known-good list, vendored as chrome/cft-builds.json).
A claimed version that never shipped (e.g. 145.0.6509.41 - build 6509 is Chrome 127's) is a
fingerprint tell a detector can check against the public version database.

Checks: crates/diting_js/js/*.js  __DITING_FULL_BUILD  { "<major>": "<build.patch>" }
Refresh the vendored list with tools/webplatform/capture/refresh_cft_builds.py (network).
"""
import json, os, re, sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
real = json.load(open(os.path.join(ROOT, "tools/webplatform/chrome/cft-builds.json")))["builds"]
# (刀19 / Phase D1e) the table lives in native Rust (dom_ua_d1e.rs: DITING_FULL_BUILD),
# with fallback scan of crates/diting_js/js/*.js.
_rs_path = os.path.join(ROOT, "crates/diting_runtime/src/webidl/dom_ua_d1e.rs")
table = {}
if os.path.exists(_rs_path):
    rs_src = open(_rs_path, encoding="utf8").read()
    m_rs = re.search(r"pub const DITING_FULL_BUILD:\s*\[.*?\]\s*=\s*\[(.*?)\];", rs_src, re.S)
    if m_rs:
        table = dict(re.findall(r'\(\s*"(\d+)"\s*,\s*"([\d.]+)"\s*\)', m_rs.group(1)))
if not table:
    _js_dir = os.path.join(ROOT, "crates/diting_js/js")
    src = "\n".join(open(os.path.join(_js_dir, fn), encoding="utf8").read()
                    for fn in sorted(os.listdir(_js_dir)) if fn.endswith(".js"))
    m = re.search(r"const __DITING_FULL_BUILD = \{(.*?)\};", src, re.S)
    if not m:
        sys.exit("check_versions: DITING_FULL_BUILD / __DITING_FULL_BUILD not found")
    table = dict(re.findall(r'"(\d+)":\s*"([\d.]+)"', m.group(1)))
bad = [(k, v) for k, v in table.items() if v not in real.get(k, [])]
for k, v in bad:
    print("FAIL: Chrome %s.0.%s was never published (not in Chrome for Testing known-good list)" % (k, v), file=sys.stderr)
if not table:
    sys.exit("check_versions: empty table")
if bad:
    sys.exit(1)
print("claimed Chrome versions are all real (%d majors checked)" % len(table))
