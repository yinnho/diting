#!/usr/bin/env python3
"""Cross-realm, isolated-world, and platform-proxy static gate.

Catches the three structural WebIDL/V8 patterns that repeatedly caused subtle
cross-realm and CDP isolated-world bugs:

  R-PROXY         Raw `v8::Proxy::new(` in `crates/diting_webidl/src` without
                  `dispatch::new_platform_proxy`, `mark_membrane_proxy_handler`,
                  or an audited internal-proxy allowlist entry. Unmarked
                  platform proxies fail `unwrap_platform_proxy`, brand checks,
                  and isolated-world membrane wrapping.
  R-PROP-CB       A `PropertyCallbackArguments` interceptor (`IndexedPropertyHandler`
                  or `NamedPropertyHandler`) calling `scope.get_current_context()`
                  directly instead of switching into the holder's creation realm
                  (`get_creation_context` / `with_*_holder_realm`). V8 invokes
                  property interceptors in the CALLER's context, not the holder's.
  R-FAST-FALLBACK Calling `dom_node_nid_and_brand_fast(` or `dom_node_nid_fast(`
                  outside `dom_wrapper/` without a nearby proxy-unwrapping
                  fallback (`unwrap_platform_proxy`, `dom_node_nid`,
                  `dom_node_nid_unwrapped`, `nid_i32`, or `nid_val`) or an
                  explicit `// fast-path:` comment explaining why the slow path
                  is handled by the caller.
  R-TC-RESET      Calling raw `<tc>.reset()` on a `v8::TryCatch` scope across
                  `diting_runtime`/`diting_webidl`/`diting_js` without checking
                  `has_terminated()` / `is_execution_terminating()` /
                  `can_continue()`. Swallowing V8 `TerminateExecution()` turns
                  a runaway page into an unkillable zombie realm; use
                  `diting_runtime::tc_reset_safe!(tc)` (or `tc_reset_or_terminate!`).

Runs in CI (ci.yml `layers` job) and locally (`python3 scripts/gate_realm.py`).
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

import audit_layers as audit  # sibling script: test-only stripping
import gate_borrow as gb      # sibling script: comment/string stripping

ROOT = Path(__file__).resolve().parent.parent
WEBIDL_SRC = ROOT / "crates" / "diting_webidl" / "src"
TC_RESET_ROOTS = (
    ROOT / "crates" / "diting_runtime" / "src",
    ROOT / "crates" / "diting_webidl" / "src",
    ROOT / "crates" / "diting_js" / "src",
)
TC_RESET_RE = re.compile(r"\b([A-Za-z_][A-Za-z0-9_]*)\.reset\s*\(\s*\)")

# Audited non-WebIDL-instance / security-barrier raw `v8::Proxy::new` files.
# Platform WebIDL objects (elements, collections, navigators, sheets, etc.)
# MUST use `dispatch::new_platform_proxy` or `dispatch::mark_membrane_proxy_handler`
# instead of being added here.
RAW_PROXY_ALLOWLIST = {
    # The platform proxy factory itself.
    "crates/diting_webidl/src/webidl/core/dispatch.rs",
    # Internal `iso_worlds` registry map Proxy (not a WebIDL instance).
    "crates/diting_webidl/src/webidl/core/world_membrane.rs",
    # Cross-origin security boundary (`WindowProxy` / `xo_loc`): must NOT
    # unconditionally unwrap across origins.
    "crates/diting_webidl/src/webidl/iframe/iframe_proxy.rs",
    # Cross-origin child global prototype bridge (`cb_xo_bridge_*`).
    "crates/diting_webidl/src/webidl/iframe/iframe_xo_isolation.rs",
    # Child iframe global named-access prototype & callable realm wrappers.
    "crates/diting_webidl/src/webidl/iframe/iframe_context.rs",
    "crates/diting_webidl/src/webidl/iframe/iframe_win_native.rs",
    # Internal `window` named-access host prototype gate.
    "crates/diting_webidl/src/webidl/dom/named_access.rs",
    # Intl/Date locale-override constructor/method proxies (ES built-ins, not DOM).
    "crates/diting_webidl/src/webidl/perf/intl_date.rs",
    "crates/diting_webidl/src/webidl/perf/intl_date_helpers.rs",
}

PROXY_NEW_RE = re.compile(r"\bv8::Proxy::new\s*\(")
PROP_CB_FN_RE = re.compile(
    r"\bfn\s+(?P<name>[A-Za-z0-9_]+)\s*(?:<[^>]*>)?\s*\([^)]*PropertyCallbackArguments[^)]*\)[^{]*\{"
)
FAST_NID_RE = re.compile(r"\bdom_node_nid(?:_and_brand)?_fast\s*\(")


def line_of(src: str, pos: int) -> int:
    return src.count("\n", 0, pos) + 1


def scan_source(rel: str, src: str) -> list[tuple[str, int, str]]:
    """Return list of `(rule, line, detail)` violations in production code."""
    hits: list[tuple[str, int, str]] = []
    prod = gb.production_text(src.splitlines())
    clean = gb.strip_comments(prod)
    lines = clean.splitlines()
    raw_lines = prod.splitlines()

    # R-PROXY: raw `v8::Proxy::new(` without nearby platform/membrane marker
    if rel not in RAW_PROXY_ALLOWLIST:
        for m in PROXY_NEW_RE.finditer(clean):
            ln = line_of(clean, m.start())
            win_start = max(0, ln - 40)
            context = "\n".join(lines[win_start:ln])
            if (
                "mark_membrane_proxy_handler" not in context
                and "mark_platform_proxy_handler" not in context
            ):
                hits.append(
                    (
                        "R-PROXY",
                        ln,
                        "raw `v8::Proxy::new` without `new_platform_proxy` or `mark_membrane_proxy_handler`",
                    )
                )

    # R-PROP-CB: PropertyCallbackArguments callback calling get_current_context directly
    for m in PROP_CB_FN_RE.finditer(clean):
        open_brace = m.end() - 1
        close_brace = gb.match_brace(clean, open_brace)
        if close_brace < 0:
            continue
        body = clean[open_brace : close_brace + 1]
        if "get_current_context(" in body and "get_creation_context(" not in body:
            ln = line_of(clean, m.start())
            hits.append(
                (
                    "R-PROP-CB",
                    ln,
                    f"`{m.group('name')}` uses `PropertyCallbackArguments` and calls `get_current_context()` directly without switching to `holder.get_creation_context()`",
                )
            )

    # R-FAST-FALLBACK: `dom_node_nid*_fast` outside `dom_wrapper` must have fallback/slow path
    if not rel.startswith("crates/diting_webidl/src/dom_wrapper"):
        for m in FAST_NID_RE.finditer(clean):
            ln = line_of(clean, m.start())
            lo = max(0, ln - 10)
            hi = min(len(lines), ln + 50)
            ctx_clean = "\n".join(lines[lo:hi])
            ctx_raw = "\n".join(raw_lines[lo:hi])
            has_fallback = any(
                tok in ctx_clean
                for tok in (
                    "unwrap_platform_proxy",
                    "dom_node_nid(",
                    "dom_node_nid_unwrapped(",
                    "nid_i32(",
                    "nid_val(",
                    "_slow(",
                    "nl_resolve_and_call_getter(",
                    "orig.call(",
                    "return false",
                    "return None",
                    "fallback",
                )
            ) or "fast-path" in ctx_raw.lower()
            if not has_fallback:
                hits.append(
                    (
                        "R-FAST-FALLBACK",
                        ln,
                        "`dom_node_nid*_fast` without nearby proxy-aware slow-path fallback",
                    )
                )

    return hits


def scan_tc_reset(rel: str, src: str) -> list[tuple[str, int, str]]:
    """R-TC-RESET: reject raw TryCatch `.reset()` calls that can swallow V8 termination."""
    if rel == "crates/diting_runtime/src/lib.rs":
        return []
    hits: list[tuple[str, int, str]] = []
    prod = gb.production_text(src.splitlines())
    clean = gb.strip_comments(prod)
    lines = clean.splitlines()
    for m in TC_RESET_RE.finditer(clean):
        var = m.group(1)
        ln = line_of(clean, m.start())
        back = "\n".join(lines[max(0, ln - 250) : ln])
        is_tc = bool(
            re.search(rf"tc_scope!\s*\(\s*let\s+(?:mut\s+)?{re.escape(var)}\b", back)
            or re.search(rf"\b{re.escape(var)}\.has_caught\(", back)
            or re.search(rf"\b{re.escape(var)}\.has_terminated\(", back)
        )
        if not is_tc:
            continue
        near = "\n".join(lines[max(0, ln - 8) : ln])
        if (
            "has_terminated" in near
            or "is_execution_terminating" in near
            or "can_continue" in near
        ):
            continue
        hits.append(
            (
                "R-TC-RESET",
                ln,
                f"raw `{var}.reset()` on a V8 TryCatch can swallow `TerminateExecution()`; use `tc_reset_safe!({var})`",
            )
        )
    return hits


def run_self_test() -> int:
    # 1. R-PROXY catches unmarked raw proxy, allows marked membrane proxy.
    bad_proxy = "fn mk(scope: &mut S, t: O, h: O) { let _ = v8::Proxy::new(scope, t, h); }\n"
    ok_proxy = (
        "fn mk(scope: &mut S, t: O, h: O, b: O) {\n"
        "  mark_membrane_proxy_handler(scope, h, b);\n"
        "  let _ = v8::Proxy::new(scope, t, h);\n"
        "}\n"
    )
    assert any(r == "R-PROXY" for r, _, _ in scan_source("crates/diting_webidl/src/webidl/foo.rs", bad_proxy))
    assert not scan_source("crates/diting_webidl/src/webidl/foo.rs", ok_proxy)

    # 2. R-PROP-CB catches get_current_context in PropertyCallbackArguments, allows holder realm helper.
    bad_cb = (
        "fn getter(scope: &mut S, args: v8::PropertyCallbackArguments<'_>) {\n"
        "  let g = scope.get_current_context().global(scope);\n"
        "}\n"
    )
    ok_cb = (
        "fn getter(scope: &mut S, args: v8::PropertyCallbackArguments<'_>) {\n"
        "  with_holder_realm(scope, args.holder(), |rs, g| {});\n"
        "}\n"
    )
    assert any(r == "R-PROP-CB" for r, _, _ in scan_source("crates/diting_webidl/src/webidl/foo.rs", bad_cb))
    assert not scan_source("crates/diting_webidl/src/webidl/foo.rs", ok_cb)

    # 3. R-FAST-FALLBACK catches bare fast-nid read without slow-path fallback.
    bad_fast = (
        "fn f(this: O) -> i32 {\n"
        "  if let Some((n, _)) = dom_node_nid_and_brand_fast(this) { return n; }\n"
        "  -1\n"
        "}\n"
    )
    ok_fast = (
        "fn f(scope: &mut S, this: O) -> Option<i32> {\n"
        "  if let Some((n, _)) = dom_node_nid_and_brand_fast(this) { return Some(n); }\n"
        "  dom_node_nid_unwrapped(scope, this)\n"
        "}\n"
    )
    assert any(r == "R-FAST-FALLBACK" for r, _, _ in scan_source("crates/diting_webidl/src/webidl/foo.rs", bad_fast))
    assert not scan_source("crates/diting_webidl/src/webidl/foo.rs", ok_fast)

    # 4. R-TC-RESET catches raw TryCatch.reset(), allows tc_reset_safe! and guarded reset.
    bad_tc = (
        "fn f(scope: &mut S) {\n"
        "  v8::tc_scope!(let tc, scope);\n"
        "  if tc.has_caught() { tc.reset(); }\n"
        "}\n"
    )
    ok_tc = (
        "fn f(scope: &mut S) {\n"
        "  v8::tc_scope!(let tc, scope);\n"
        "  if tc.has_caught() && !tc.has_terminated() { tc.reset(); }\n"
        "}\n"
    )
    assert any(r == "R-TC-RESET" for r, _, _ in scan_tc_reset("crates/diting_js/src/foo.rs", bad_tc))
    assert not scan_tc_reset("crates/diting_js/src/foo.rs", ok_tc)

    print("ok   realm gate self-test: 8/8 cases")
    return 0


def main(argv: list[str]) -> int:
    if "--self-test" in argv:
        return run_self_test()

    total_hits = 0
    for rs in sorted(WEBIDL_SRC.rglob("*.rs")):
        if rs.name == "tests.rs" or "tests" in rs.parts:
            continue
        rel = rs.relative_to(ROOT).as_posix()
        src = rs.read_text(encoding="utf-8")
        for rule, ln, msg in scan_source(rel, src):
            print(f"FAIL {rule} {rel}:{ln}: {msg}")
            total_hits += 1

    for tc_root in TC_RESET_ROOTS:
        for rs in sorted(tc_root.rglob("*.rs")):
            if rs.name == "tests.rs" or rs.name.endswith("_tests.rs") or "tests" in rs.parts:
                continue
            rel = rs.relative_to(ROOT).as_posix()
            src = rs.read_text(encoding="utf-8")
            for rule, ln, msg in scan_tc_reset(rel, src):
                print(f"FAIL {rule} {rel}:{ln}: {msg}")
                total_hits += 1

    if total_hits:
        print(f"realm gate: FAILED ({total_hits} hit(s))")
        return 1
    print("ok   realm gate: 0 hit(s)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
