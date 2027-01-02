#!/usr/bin/env python3
"""Layering audit — ARCHITECTURE.md §2 rules R1–R4 + §6 ratchet, grep level, zero deps.

Runs in CI (ci.yml `layers` job) and locally (`python3 scripts/audit_layers.py`).
Reads source as text — it is a tripwire against accidental boundary crossings,
not a proof of layering; the compile-time guarantee is the workspace dep graph.

Checks:
  R1a  downward only  — engine code never names a product module (`crate::server`,
                        `crate::session`, ...) at any depth.
  R1b  nothing imports faces — outside the face modules themselves (+ the bin
                        root), no product file references `crate::{routers,
                        firecrawl_compat,doctor_cli}`.
  R2a  engine purity  — crates/diting/Cargo.toml never grows a faces/product
                        dependency (axum, tower-http, ...).
  R2b  engine purity  — engine source never references blitz crates or the
                        product cross-check pipeline (comment-stripped, so
                        doc mentions of upstream bugs are fine).
  R3   faces are thin — no `unsafe` anywhere in a face (comment-stripped).
  R4   one owner for the document-start group — the product crate does not
       declare a `preload_scripts` or `user_preload_scripts` field. `Page`
       holds both; HTTP calls the setters.
  G    god-file ratchet — production line count only. Lines inside
                        #[cfg(test)]-gated items (and whole files named tests.rs,
                        or reachable only via a #[cfg(test)] `mod name;` decl)
                        do not count. Cap is GOD_FILE_CAP; files over the cap at
                        ratchet time are grandfathered at their production count
                        and may not grow. Splitting or shedding tests that drop a
                        file under the cap retires its grandfather entry. Intent:
                        catch real prod bloat, not incentivize split-for-cap of
                        colocated tests.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ENGINE = ROOT / "crates" / "diting"
# #58: the engine is the facade plus its body crates; every engine rule runs
# over all of them. The runtime/ops pair is engine substrate too: leaving it
# outside this list used to exempt it from the same boundary and god-file
# tripwires.
ENGINE_CRATES = [ENGINE] + [
    ROOT / "crates" / c
    for c in ("diting_env", "diting_dom", "diting_css", "diting_imgcodec", "diting_html2md",
              "diting_layout", "diting_gpu", "diting_net", "diting_js", "diting_page", "diting_ops",
              "diting_runtime_core", "diting_runtime", "diting_webidl_tables", "diting_webidl")
]
PRODUCT = ROOT / "crates/diting-browser/src"
AUTHORING_CRATE = ROOT / "crates/diting_authoring"
AUTHORING = AUTHORING_CRATE / "src"

AUTHORING_DENY_DEPS = (
    "axum",
    "tower",
    "tower-http",
    "http-body-util",
    "rusqlite",
    "ureq",
    "tracing-subscriber",
    "anyhow",
    "stylo",
    "diting-browser",
)

# The faces: doors hold routing/parameter structs only (R3), and nothing may
# import them (R1b) — main.rs is the bin root doing assembly, so it may.
FACE_MODULES = (
    "routers",
    "firecrawl_compat",
    "firecrawl_routes",
    "doctor_cli",
    "oneshot_cli",
    "setup_cli",
    "ui_check_cli",
    "ui_compositor",
    "cdp",
    "webdriver",
    "bidi",
    "mcp",
)
FACE_PATHS = (
    PRODUCT / "routers",
    PRODUCT / "firecrawl_compat.rs",
    PRODUCT / "firecrawl_routes.rs",
    PRODUCT / "doctor_cli.rs",
    PRODUCT / "oneshot_cli.rs",
    PRODUCT / "setup_cli.rs",
    PRODUCT / "ui_check_cli.rs",
    PRODUCT / "ui_compositor",
    PRODUCT / "cdp",
    PRODUCT / "webdriver.rs",
    PRODUCT / "webdriver",
    PRODUCT / "bidi",
    PRODUCT / "mcp.rs",
    PRODUCT / "main.rs",
)

# R1b documented exceptions: (repo-relative file, imported face) -> reason.
# Every entry must carry an open issue; the fix batch deletes the entry.
# (The table's first and so far only entry — session/interact reaching up
# into the CDP Input face, issue #47 — was deleted when the mouse-event
# builders moved down into core.)
R1B_EXCEPTIONS: dict[tuple[str, str], str] = {}

# Faces/product crates the engine must never depend on (R2a). Anything the
# engine legitimately needs (wreq, tokio, html5ever, ...) is absent here.
ENGINE_DENY_DEPS = (
    "axum",
    "tower",
    "tower-http",
    "http-body-util",
    "pulldown-cmark",
    "scraper",
    "html2md",
    "rusqlite",
    "ureq",
    "tracing-subscriber",
    "anyhow",
    "stylo",
)

GOD_FILE_CAP = 1500
# Repo-relative path -> production line count at last rebase (2026-10-13;
# rebased 2026-11-05 to post-fmt counts — the whole-repo cargo fmt (ecccd14)
# reflowed lines without adding code; the ratchet still bites on growth past
# these). Counts exclude #[cfg(test)]-gated items (see count_production_lines).
# These are the acknowledged god files the split program is chewing through;
# growth past the recorded production count fails CI. A file that falls to
# <= GOD_FILE_CAP production lines must leave this table (retire). Removing a
# file without removing its entry also fails (stale ratchet).
GOD_FILE_GRANDFATHER = {
    # bootstrap.js retired at 刀67: 17,447 -> 1,487 production lines, under the
    # cap — now enforced by the ordinary 1,500-line gate like every other file.
    # diting_layout/src/lib.rs retired 2026-11-13: 11,574 -> under the cap
    # after the table/cascade/solve/collect/float/element/text/replaced/flow
    # moves. The ordinary 1,500-line gate holds it now.
    # diting_css/src/lib.rs retired 2026-11-13: 6,727 -> under the cap
    # after the parse, cascade, apply, and ComputedStyle moves. The
    # ordinary 1,500-line gate holds it now.
    # diting_layout/src/paint.rs retired 2026-11-13: 3,260 -> under the cap
    # after Canvas and the band replay left the file. The ordinary
    # 1,500-line gate holds it now.
    # fork_deltas.rs retired 2026-11-10 (#64): the whole file is test-only —
    # `#[cfg(test)] mod fork_deltas;` in lib.rs — but the gate lived outside
    # the file, so the counter billed its 2,930 lines as production. Files
    # reachable only through a cfg(test)-gated mod decl are now exempt (see
    # cfg_test_mod_files), same spirit as tests.rs.
    # diting_js/src/runtime.rs retired 2026-11-13: remote-object eval
    # left the file under the cap. The ordinary 1,500-line gate holds it now.
    # diting_dom/src/tree.rs retired 2026-11-13: shadow-root walks left
    # the file under the cap. The ordinary 1,500-line gate holds it now.
    # svg_root.js retired to native Rust in Phase D1q (svg_*_d1q.rs).
    # domcore.js retired to native Rust in Phase D2b (domcore_*_d2.rs).
}

# Generated Chrome 157 WebIDL Rust truth tables, freshness-gated byte-for-byte
# by tools/webplatform/check_fresh.sh against tools/webplatform/gen/gen_webidl_rust.py.
GOD_FILE_GENERATED = {
    "crates/diting_webidl_tables/src/tables_gen.rs",
    "crates/diting_webidl_tables/src/finalize_gen.rs",
    "crates/diting_webidl_tables/src/reflect_gen.rs",
    "crates/diting_webidl_tables/src/extras_gen.rs",
}

_BLOCK_COMMENT = re.compile(r"/\*.*?\*/", re.S)


def strip_comments(text: str) -> str:
    """Drop /* */ blocks and // line tails so rule matches only live code."""
    text = _BLOCK_COMMENT.sub("", text)
    return "\n".join(re.sub(r"//.*$", "", line) for line in text.splitlines())


def rs_files(base: Path) -> list[Path]:
    return sorted(p for p in base.rglob("*.rs") if p.is_file())


def engine_rs_files() -> list[Path]:
    return [f for c in ENGINE_CRATES for f in rs_files(c)]


def top_modules(base: Path) -> set[str]:
    """Top-level module names of a crate: src/*.rs stems + src/ subdirs."""
    names = {p.stem for p in base.glob("*.rs") if p.is_file()}
    names |= {p.name for p in base.iterdir() if p.is_dir()}
    return names


def in_face(path: Path) -> bool:
    return any(path == f or f in path.parents for f in FACE_PATHS if f.is_file() or f.is_dir())


def rel(path: Path) -> str:
    return path.relative_to(ROOT).as_posix()


def check_r1a() -> list[str]:
    """Engine and authoring crates never name a product module."""
    engine_mods = set().union(*(top_modules(c / "src") for c in ENGINE_CRATES))
    product_only = top_modules(PRODUCT) - engine_mods - {"main"}
    pattern = re.compile(rf"\bcrate::({'|'.join(sorted(product_only))})\b")
    out = []
    for f in engine_rs_files():
        for i, line in enumerate(strip_comments(f.read_text()).splitlines(), 1):
            m = pattern.search(line)
            if m:
                out.append(
                    f"{rel(f)}:{i}: engine names product module `{m.group(1)}` — "
                    "R1 downward-only (ARCHITECTURE.md §2)"
                )
    auth_mods = top_modules(AUTHORING)
    auth_product_only = top_modules(PRODUCT) - auth_mods - {"main"}
    auth_pattern = re.compile(
        rf"(?:\bcrate::({'|'.join(sorted(auth_product_only))})\b|(?<!diting::)\bditing_browser::)"
    )
    for f in rs_files(AUTHORING):
        for i, line in enumerate(strip_comments(f.read_text()).splitlines(), 1):
            m = auth_pattern.search(line)
            if m:
                out.append(
                    f"{rel(f)}:{i}: authoring names product module `{m.group(0)}` — "
                    "R1 downward-only (ARCHITECTURE.md §2)"
                )
    return out


def check_r1b() -> list[str]:
    """Nothing outside the faces imports a face."""
    pattern = re.compile(rf"\bcrate::({'|'.join(FACE_MODULES)})\b")
    out = []
    for f in rs_files(PRODUCT):
        if in_face(f):
            continue
        for i, line in enumerate(strip_comments(f.read_text()).splitlines(), 1):
            m = pattern.search(line)
            if m:
                key = (rel(f), m.group(1))
                if key in R1B_EXCEPTIONS:
                    continue
                out.append(
                    f"{rel(f)}:{i}: core imports face `{m.group(1)}` — "
                    "nothing imports faces (ARCHITECTURE.md §2 R1)"
                )
    return out


def check_r2a() -> list[str]:
    """Engine and authoring Cargo.toml carry no faces/product dependency."""
    pattern = re.compile(rf"^\s*({'|'.join(ENGINE_DENY_DEPS)})\w*\s*=", re.M)
    out = []
    for manifest in (c / "Cargo.toml" for c in ENGINE_CRATES):
        for i, line in enumerate(manifest.read_text().splitlines(), 1):
            if pattern.search(line):
                out.append(
                    f"{rel(manifest)}:{i}: engine depends on `{line.split('=')[0].strip()}` — "
                    "R2 engine purity: faces/product crates belong in the product Cargo.toml"
                )
    auth_pattern = re.compile(rf"^\s*({'|'.join(AUTHORING_DENY_DEPS)})\w*\s*=", re.M)
    auth_manifest = AUTHORING_CRATE / "Cargo.toml"
    for i, line in enumerate(auth_manifest.read_text().splitlines(), 1):
        if auth_pattern.search(line):
            out.append(
                f"{rel(auth_manifest)}:{i}: authoring depends on `{line.split('=')[0].strip()}` — "
                "R2 authoring purity: faces/product crates belong in the product Cargo.toml"
            )
    return out


def check_r2b() -> list[str]:
    """Engine and authoring source never reference blitz crates / the product cross-check."""
    pattern = re.compile(r"use\s+blitz|blitz\w*::|screenshot_reference")
    out = []
    for f in engine_rs_files() + rs_files(AUTHORING):
        for i, line in enumerate(strip_comments(f.read_text()).splitlines(), 1):
            if pattern.search(line):
                out.append(
                    f"{rel(f)}:{i}: crate references the blitz reference pipeline — "
                    "R2 purity (cross-checks live in the product crate)"
                )
    return out


def check_r3() -> list[str]:
    """Faces and authoring carry no unsafe (and stay thin enough to review by eye)."""
    out = []
    test_only_mods = cfg_test_mod_files([PRODUCT, AUTHORING])
    for f in rs_files(PRODUCT):
        if not in_face(f) or f in test_only_mods or f.name == "tests.rs":
            continue
        for i, line in enumerate(strip_comments(f.read_text()).splitlines(), 1):
            if re.search(r"\bunsafe\b", line):
                out.append(f"{rel(f)}:{i}: `unsafe` in a face — R3 faces are thin")
    for f in rs_files(AUTHORING):
        if f in test_only_mods or f.name == "tests.rs":
            continue
        for i, line in enumerate(strip_comments(f.read_text()).splitlines(), 1):
            if re.search(r"\bunsafe\b", line):
                out.append(f"{rel(f)}:{i}: `unsafe` in diting_authoring — R3 authoring stays safe")
    return out


def is_attr_line(line: str) -> bool:
    return bool(re.match(r"^\s*#\[", line))


def is_test_only_cfg_attr(line: str) -> bool:
    """True when this attribute gates the following item to test builds only.

    Matches `#[cfg(test)]` and `#[cfg(all(..., test, ...))]`.
    Does not match `#[cfg(not(test))]`, bare features, or `any(test, ...)`
    (the latter can still compile into non-test binaries).
    Multi-line cfg attributes are left alone (conservative: still counted).
    """
    s = line.strip()
    m = re.match(r"#\[cfg\s*\((.*)\)\s*\]\s*$", s)
    if not m:
        return False
    inner = m.group(1).strip()
    if inner == "test":
        return True
    if re.search(r"\bnot\s*\(\s*test\s*\)", inner):
        return False
    if inner.startswith("all(") and re.search(r"(^|[\s,(])test([\s,)]|$)", inner):
        return True
    return False


def _skip_rust_item(lines: list[str], i: int) -> int:
    """Advance past an attribute stack (if any) and the following Rust item."""
    n = len(lines)
    while i < n and is_attr_line(lines[i]):
        i += 1
    while i < n and (not lines[i].strip() or lines[i].lstrip().startswith("//")):
        i += 1
    if i >= n:
        return i
    depth = 0
    seen_brace = False
    while i < n:
        in_str = False
        esc = False
        for ch in lines[i]:
            if in_str:
                if esc:
                    esc = False
                elif ch == "\\":
                    esc = True
                elif ch == '"':
                    in_str = False
                continue
            if ch == '"':
                in_str = True
                continue
            if ch == "{":
                depth += 1
                seen_brace = True
            elif ch == "}":
                depth = max(0, depth - 1)
            elif ch == ";" and not seen_brace and depth == 0:
                return i + 1
        if seen_brace and depth == 0:
            return i + 1
        i += 1
    return i


def count_production_lines(path: Path) -> int:
    """Line count that feeds the god-file ratchet.

    .rs: drop #[cfg(test)]-gated items (attribute stack + item body). Colocated
    `tests.rs` files are skipped entirely by check_god_files — same exemption
    spirit as inline cfg(test) modules.
    """
    text = path.read_text()
    if path.suffix != ".rs":
        return len(text.splitlines())
    lines = text.splitlines()
    i = 0
    n = 0
    while i < len(lines):
        if is_attr_line(lines[i]):
            j = i
            test_gated = False
            while j < len(lines) and is_attr_line(lines[j]):
                if is_test_only_cfg_attr(lines[j]):
                    test_gated = True
                j += 1
            if test_gated:
                i = _skip_rust_item(lines, i)
                continue
        n += 1
        i += 1
    return n


def cfg_test_mod_files(bases: list[Path]) -> set[Path]:
    """Files whose only inclusion is a `#[cfg(test)] mod name;` declaration.

    The gate lives in the parent (lib.rs), so the module file itself carries
    no marker and the god-file ratchet would bill its whole body as
    production. Same exemption spirit as tests.rs — fork_deltas.rs and its
    siblings are documented test-only regression ports (lib.rs header).
    Attr stack must be contiguous (rustc attachment rule), so a stray
    comment between attr and decl does not falsely gate a file.
    """
    mod_re = re.compile(r"^\s*mod\s+([a-z_][a-z0-9_]*)\s*;")
    gated: set[Path] = set()
    for base in bases:
        for f in rs_files(base):
            lines = f.read_text().splitlines()
            for i, line in enumerate(lines):
                m = mod_re.match(line)
                if not m:
                    continue
                j = i - 1
                test_gated = False
                while j >= 0 and is_attr_line(lines[j]):
                    if is_test_only_cfg_attr(lines[j]):
                        test_gated = True
                    j -= 1
                if not test_gated:
                    continue
                name = m.group(1)
                # Rust 2018 module resolution: crate roots and mod.rs look in
                # the current directory; a file module such as tests.rs looks in
                # its same-named subdirectory. Resolving both shapes here used
                # to mark a production sibling (cdp/fetch.rs) test-only merely
                # because tests/fetch.rs shared its stem.
                base = f.parent if f.name in ("lib.rs", "main.rs", "mod.rs") else f.parent / f.stem
                cands = [base / f"{name}.rs", base / name / "mod.rs"]
                for cand in cands:
                    if cand.exists():
                        gated.add(cand)
                        break
    return gated


def check_r4() -> list[str]:
    """Product does not keep its own document-start script group.

    `Page` owns `user_preload_scripts` (what the caller registered) and
    `preload_scripts` (what runs, after the product merges host recipes).
    A field of either name in the product crate is a second owner. The
    tripwire is the field declaration, not the setter call.
    """
    pattern = re.compile(
        r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?(?:user_)?preload_scripts\s*:"
    )
    out = []
    for f in rs_files(PRODUCT) + rs_files(AUTHORING):
        for i, line in enumerate(strip_comments(f.read_text()).splitlines(), 1):
            if pattern.search(line):
                out.append(
                    f"{rel(f)}:{i}: product/authoring declares a document-start script field — "
                    "R4 the group lives on diting_page::Page"
                )
    return out


def check_god_files() -> list[str]:
    """Ratchet: production-line cap for new files, no growth for grandfathered ones."""
    out = []
    seen = set()
    files = rs_files(PRODUCT) + rs_files(AUTHORING) + engine_rs_files()
    test_only_mods = cfg_test_mod_files([PRODUCT, AUTHORING] + ENGINE_CRATES)
    for f in files:
        if f.name == "tests.rs":  # colocated contract suites are a feature, not debt
            continue
        if f in test_only_mods:  # gate sits on the mod decl, not in the file
            continue
        lines = count_production_lines(f)
        key = rel(f)
        if key in GOD_FILE_GENERATED:
            continue
        if key in GOD_FILE_GRANDFATHER:
            seen.add(key)
            cap = GOD_FILE_GRANDFATHER[key]
            if lines > cap:
                out.append(
                    f"{key}: grew {cap} -> {lines} production lines — grandfathered god "
                    "files only shrink; split production code (ARCHITECTURE.md §6 P2). "
                    "Inline #[cfg(test)] does not count toward this total."
                )
            elif lines <= GOD_FILE_CAP:
                out.append(
                    f"{key}: {lines} production lines is under the {GOD_FILE_CAP}-line "
                    "cap — retire this grandfather entry"
                )
        elif lines > GOD_FILE_CAP:
            out.append(
                f"{key}: {lines} production lines exceeds the {GOD_FILE_CAP}-line god-file "
                "cap — split production code (ARCHITECTURE.md §6 P2). "
                "Inline #[cfg(test)] / tests.rs do not count; do not split for the cap alone."
            )
    for key in sorted(set(GOD_FILE_GRANDFATHER) - seen):
        out.append(f"{key}: grandfather entry is stale (file gone) — remove it from the ratchet")
    return out



def main() -> int:
    checks = [
        ("R1a engine never names product", check_r1a),
        ("R1b nothing imports faces", check_r1b),
        ("R2a engine deps stay engine-only", check_r2a),
        ("R2b engine carries no blitz refs", check_r2b),
        ("R3 faces carry no unsafe", check_r3),
        ("R4 document-start group has one owner", check_r4),
        ("G god-file ratchet", check_god_files),
    ]
    failed = False
    for name, fn in checks:
        violations = fn()
        if violations:
            failed = True
            print(f"FAIL {name}")
            for v in violations:
                print(f"     {v}")
        else:
            print(f"ok   {name}")
    if R1B_EXCEPTIONS:
        print(f"note R1b carries {len(R1B_EXCEPTIONS)} documented exception(s):")
        for (f, face), why in R1B_EXCEPTIONS.items():
            print(f"     {f} -> crate::{face}: {why}")
    print("layering audit: " + ("FAILED" if failed else "clean"))
    return 1 if failed else 0


def _self_test() -> None:
    """Fixtures for count_production_lines; `python3 scripts/audit_layers.py --self-test`."""
    import tempfile

    sample = """fn prod() {}

#[cfg(test)]
mod tests {
    fn t() {}
}

#[cfg(not(test))]
fn only_prod() {}

#[cfg(all(test, feature = "x"))]
fn test_only() {}
"""
    with tempfile.TemporaryDirectory() as td:
        p = Path(td) / "x.rs"
        p.write_text(sample)
        got = count_production_lines(p)
        # Keep: fn prod, blank, blank-after-skip, not(test) attr, only_prod, blank.
        # Drop: cfg(test) mod block and all(test) fn.
        assert got == 6, f"expected 6 production lines, got {got}"

    img = ROOT / "crates" / "diting_layout" / "src" / "image.rs"
    assert img.is_file(), f"missing self-test fixture: {img}"
    total = len(img.read_text().splitlines())
    prod = count_production_lines(img)
    assert prod < GOD_FILE_CAP, (prod, GOD_FILE_CAP)
    assert prod < total, (prod, total)
    assert total - prod > 500, "image.rs should still carry a large inline test suite"


if __name__ == "__main__":
    if "--self-test" in sys.argv:
        _self_test()
        print("audit_layers self-test: ok")
        sys.exit(0)
    sys.exit(main())
