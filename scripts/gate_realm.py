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


def _header_before_brace(src: str, open_brace: int) -> str:
    """Return the statement/control header immediately preceding `{` at `open_brace`."""
    i = open_brace - 1
    paren = 0
    while i >= 0:
        ch = src[i]
        if ch == ")":
            paren += 1
        elif ch == "(":
            if paren == 0:
                break
            paren -= 1
        elif paren == 0 and ch in ";{}":
            break
        i -= 1
    return src[i + 1 : open_brace].strip()


def _preceding_if_header(src: str, else_pos: int) -> str:
    """Given the start of `else` (or `else if`), return the matching `if` header before it."""
    j = else_pos - 1
    while j >= 0 and src[j].isspace():
        j -= 1
    if j < 0 or src[j] != "}":
        return ""
    depth = 1
    k = j - 1
    while k >= 0 and depth > 0:
        if src[k] == "}":
            depth += 1
        elif src[k] == "{":
            depth -= 1
            if depth == 0:
                return _header_before_brace(src, k)
        k -= 1
    return ""


def _tc_reset_is_guarded(clean: str, pos: int, var: str, back: str) -> bool:
    """True only when `<var>.reset()` at `pos` is genuinely guarded against V8 termination.

    Rejects:
      - Unconditional `tc.reset()` after a mere `let cc = tc.can_continue();`
      - `tc.reset()` placed AFTER a closed `if !tc.has_terminated() { ... }`
      - `tc.reset()` placed INSIDE a positive `if tc.has_terminated() { ... }`
    """
    ev = re.escape(var)
    term_pos = re.compile(
        rf"(?<![!.])\b{ev}\.(?:has_terminated|is_execution_terminating)\s*\(\s*\)"
        rf"|!\s*{ev}\.can_continue\s*\(\s*\)"
    )
    term_neg = re.compile(
        rf"!\s*{ev}\.(?:has_terminated|is_execution_terminating)\s*\(\s*\)"
        rf"|(?<![!.])\b{ev}\.can_continue\s*\(\s*\)"
    )
    term_vars = re.findall(
        rf"\blet\s+(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=\s*[^;]*\b{ev}\.(?:has_terminated|is_execution_terminating)\s*\(\s*\)",
        back,
    )
    neg_var_res = [re.compile(rf"!\s*\b{re.escape(tv)}\b") for tv in term_vars]
    pos_var_res = [re.compile(rf"(?<![!.])\b{re.escape(tv)}\b") for tv in term_vars]

    def has_pos(text: str) -> bool:
        return bool(term_pos.search(text)) or any(r.search(text) for r in pos_var_res)

    def has_neg(text: str) -> bool:
        return bool(term_neg.search(text)) or any(r.search(text) for r in neg_var_res)

    # Walk outward across enclosing `{ ... }` blocks up to the enclosing `tc_scope!`.
    enclosing_opens: list[int] = []
    i = pos - 1
    depth = 0
    while i >= 0 and len(enclosing_opens) < 6:
        ch = clean[i]
        if ch == "}":
            depth += 1
        elif ch == "{":
            if depth == 0:
                enclosing_opens.append(i)
            else:
                depth -= 1
        i -= 1

    # 1. Check immediately enclosing headers and outer `if` / `else` / `.then` guards.
    for idx, open_b in enumerate(enclosing_opens):
        hdr = _header_before_brace(clean, open_b)
        is_else = bool(re.match(r"^else\b", hdr))
        # Reject resetting directly inside a positive `if tc.has_terminated() { ... }`.
        if idx == 0 and not is_else and re.search(r"\bif\b", hdr):
            if has_pos(hdr) and not has_neg(hdr):
                return False
        if has_neg(hdr):
            return True
        if is_else:
            # Find the `else` token position directly before `open_b`.
            else_idx = clean.rfind("else", max(0, open_b - len(hdr) - 8), open_b)
            if else_idx >= 0:
                prev_hdr = _preceding_if_header(clean, else_idx)
                if prev_hdr and has_pos(prev_hdr) and not has_neg(prev_hdr):
                    return True
        # Stop climbing past the function signature or macro definition boundary.
        if re.search(r"\bfn\s+[A-Za-z0-9_]+", hdr):
            break

    # 2. Check sibling early-exit guards (`if <term_pos> { ... return/break/continue ... }`)
    #    earlier in any enclosing block up to `tc_scope!`.
    for open_b in enclosing_opens:
        prefix = clean[open_b + 1 : pos]
        scan_i = 0
        while scan_i < len(prefix):
            m_if = re.search(r"\bif\b", prefix[scan_i:])
            if not m_if:
                break
            if_start = scan_i + m_if.start()
            # Find the `{` opening this `if`'s body (skipping nested parens).
            j = if_start + 2
            paren = 0
            while j < len(prefix):
                c = prefix[j]
                if c == "(":
                    paren += 1
                elif c == ")":
                    paren = max(0, paren - 1)
                elif c == "{" and paren == 0:
                    break
                elif c in ";}" and paren == 0:
                    j = len(prefix)
                    break
                j += 1
            if j >= len(prefix) or prefix[j] != "{":
                scan_i = if_start + 2
                continue
            cond = prefix[if_start + 2 : j]
            close_b = gb.match_brace(prefix, j)
            if close_b < 0:
                break
            body = prefix[j + 1 : close_b]
            # Only an `if` that has already closed before `pos` AND exits control flow guards subsequent lines.
            if has_pos(cond) and not has_neg(cond):
                if re.search(r"\b(?:return|break|continue)\b", body):
                    return True
            scan_i = close_b + 1
        if re.search(rf"tc_scope!\s*\(\s*let\s+(?:mut\s+)?{ev}\b", prefix):
            break

    return False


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
        if _tc_reset_is_guarded(clean, m.start(), var, back):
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

    # 4. R-TC-RESET catches raw TryCatch.reset() (including unguarded `let cc = tc.can_continue()`,
    #    reset after a closed `!has_terminated()` block, and reset inside positive `if has_terminated()`),
    #    while allowing genuinely guarded resets.
    bad_tc = (
        "fn f(scope: &mut S) {\n"
        "  v8::tc_scope!(let tc, scope);\n"
        "  if tc.has_caught() { tc.reset(); }\n"
        "}\n"
    )
    bad_tc_cc = (
        "fn f(scope: &mut S) {\n"
        "  v8::tc_scope!(let tc, scope);\n"
        "  let cc = tc.can_continue();\n"
        "  if tc.has_caught() { tc.reset(); }\n"
        "}\n"
    )
    bad_tc_after_if = (
        "fn f(scope: &mut S) {\n"
        "  v8::tc_scope!(let tc, scope);\n"
        "  if tc.has_caught() {\n"
        "    if !tc.has_terminated() { log(); }\n"
        "    tc.reset();\n"
        "  }\n"
        "}\n"
    )
    bad_tc_pos = (
        "fn f(scope: &mut S) {\n"
        "  v8::tc_scope!(let tc, scope);\n"
        "  if tc.has_terminated() { tc.reset(); return; }\n"
        "}\n"
    )
    ok_tc = (
        "fn f(scope: &mut S) {\n"
        "  v8::tc_scope!(let tc, scope);\n"
        "  if tc.has_caught() && !tc.has_terminated() { tc.reset(); }\n"
        "}\n"
    )
    ok_tc_early = (
        "fn f(scope: &mut S) {\n"
        "  v8::tc_scope!(let tc, scope);\n"
        "  if tc.has_terminated() { return; }\n"
        "  if tc.has_caught() { tc.reset(); }\n"
        "}\n"
    )
    ok_tc_else = (
        "fn f(scope: &mut S) {\n"
        "  v8::tc_scope!(let tc, scope);\n"
        "  if tc.has_terminated() || tc.is_execution_terminating() {\n"
        "    return;\n"
        "  } else {\n"
        "    tc.reset();\n"
        "  }\n"
        "}\n"
    )
    assert any(r == "R-TC-RESET" for r, _, _ in scan_tc_reset("crates/diting_js/src/foo.rs", bad_tc))
    assert any(r == "R-TC-RESET" for r, _, _ in scan_tc_reset("crates/diting_js/src/foo.rs", bad_tc_cc))
    assert any(r == "R-TC-RESET" for r, _, _ in scan_tc_reset("crates/diting_js/src/foo.rs", bad_tc_after_if))
    assert any(r == "R-TC-RESET" for r, _, _ in scan_tc_reset("crates/diting_js/src/foo.rs", bad_tc_pos))
    assert not scan_tc_reset("crates/diting_js/src/foo.rs", ok_tc)
    assert not scan_tc_reset("crates/diting_js/src/foo.rs", ok_tc_early)
    assert not scan_tc_reset("crates/diting_js/src/foo.rs", ok_tc_else)

    print("ok   realm gate self-test: 13/13 cases")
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
