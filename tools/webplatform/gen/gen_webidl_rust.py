#!/usr/bin/env python3
"""Chrome-157 WebIDL -> Rust static WebIdlRegistry table generator.

Single generator replacing the legacy JS surface/shape/stub patch chain
(docs/WEBIDL-NATIVE-REFACTOR.md Layer 0 -> Layer 2).

Inputs:
  - tools/webplatform/chrome/shape-audit-truth-157.json (exact Chrome 157
    inheritance, member order, kinds, arities, flags, constants, symbols)
  - tools/webplatform/chrome/winorder-truth-157.json (exact Window key order)
  - tools/webplatform/gen/gen_stub_members.py (PROMISE_METHODS single source)
  - crates/diting_js/src/webapi/bindings.toml (scope + native Rust bindings)

Outputs:
  - crates/diting_js/src/webapi/tables_gen.rs (compact static Rust tables,
    verified by tools/webplatform/check_fresh.sh)

Usage:
  python3 tools/webplatform/gen/gen_webidl_rust.py [out.rs] [--mode all|scoped] [--report]
"""

import json
import os
import re
import sys
import tomllib
from collections import defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
WP = os.path.abspath(os.path.join(HERE, ".."))
ROOT = os.path.abspath(os.path.join(WP, "..", ".."))

SHAPE_157 = os.path.join(WP, "chrome", "shape-audit-truth-157.json")
WINORDER_157 = os.path.join(WP, "chrome", "winorder-truth-157.json")
BINDINGS_TOML = os.path.join(ROOT, "crates", "diting_js", "src", "webapi", "bindings.toml")
DEFAULT_OUT = os.path.join(ROOT, "crates", "diting_js", "src", "webapi", "tables_gen.rs")

sys.path.insert(0, HERE)
from gen_stub_members import PROMISE_METHODS  # noqa: E402

# Pure V8 ECMAScript intrinsics (never declared as WebIDL interfaces).
ECMASCRIPT_BUILTINS = {
    "AggregateError", "Array", "ArrayBuffer", "AsyncDisposableStack",
    "BigInt", "BigInt64Array", "BigUint64Array", "Boolean", "DataView",
    "Date", "DisposableStack", "Error", "EvalError", "FinalizationRegistry",
    "Float16Array", "Float32Array", "Float64Array", "Function", "Int16Array",
    "Int32Array", "Int8Array", "Iterator", "Map", "Number", "Object",
    "Promise", "Proxy", "RangeError", "ReferenceError", "RegExp", "Set",
    "SharedArrayBuffer", "String", "SuppressedError", "Symbol", "SyntaxError",
    "TypeError", "URIError", "Uint16Array", "Uint32Array", "Uint8Array",
    "Uint8ClampedArray", "WeakMap", "WeakRef", "WeakSet",
}

# Built-in Segment 0 interfaces owned directly by diting_runtime::native::builtin_registry.
SEGMENT0_BUILTINS = {
    "DOMRectReadOnly", "DOMRect", "DOMPointReadOnly", "DOMPoint", "DOMException",
}

PROMISE_TAG_TO_STUB = {
    "u": "StubReturn::Undefined",
    "f": "StubReturn::False",
    "a": "StubReturn::EmptyArray",
    "o": "StubReturn::EmptyObject",
    "n": "StubReturn::Null",
    "c": "StubReturn::EmptyObject",
    "d": "StubReturn::EmptyObject",
    "x": "StubReturn::Undefined",
    "r": "StubReturn::NotSupportedError",
}

SYMBOL_MAP = {
    "Symbol(Symbol.iterator)": "WellKnownSymbol::Iterator",
    "Symbol(Symbol.asyncIterator)": "WellKnownSymbol::AsyncIterator",
    "Symbol(Symbol.toStringTag)": "WellKnownSymbol::ToStringTag",
    "Symbol(Symbol.toPrimitive)": "WellKnownSymbol::ToPrimitive",
    "Symbol(Symbol.unscopables)": "WellKnownSymbol::Unscopables",
    "Symbol(Symbol.match)": "WellKnownSymbol::Match",
    "Symbol(Symbol.hasInstance)": "WellKnownSymbol::HasInstance",
}

BRAND_BASE = 0x1000


def rust_str(s: str) -> str:
    return json.dumps(s, ensure_ascii=True)


def rust_const_ident(name: str) -> str:
    s = re.sub(r"[^A-Za-z0-9]+", "_", name).upper()
    if s and s[0].isdigit():
        s = "_" + s
    return s


def parse_flags(flag_str: str) -> str:
    """Convert Chrome truth 3-char flags ('ecw', 'ec', '-cw', 'e--', etc.) to attr_flags expr."""
    if flag_str in ("ecw", "ec"):
        return "attr_flags::NONE"
    if flag_str == "e--":
        return "attr_flags::CONST"
    parts = []
    if len(flag_str) >= 1 and flag_str[0] != "e":
        parts.append("attr_flags::DONT_ENUM")
    if len(flag_str) >= 2 and flag_str[1] != "c":
        parts.append("attr_flags::DONT_DELETE")
    if len(flag_str) >= 3 and flag_str[2] != "w":
        parts.append("attr_flags::READ_ONLY")
    if not parts:
        return "attr_flags::NONE"
    return " | ".join(parts)


def parse_kind(kind_str: str):
    """Parse shape-audit kind string like 'function:2:ecw', 'ro:ec', 'rw:ec', 'number:e--'."""
    parts = kind_str.split(":")
    head = parts[0]
    if head == "function":
        arity = int(parts[1]) if len(parts) >= 3 else 0
        flags = parts[-1] if len(parts) >= 2 else "ecw"
        return ("function", arity, flags)
    flags = parts[1] if len(parts) >= 2 else "ec"
    return (head, 0, flags)


def topo_and_euler(selected: list[str], shapes: dict) -> tuple[list[str], dict[str, tuple[int, int]]]:
    """Topologically sort interfaces (parent before child) and compute DFS Euler brand intervals."""
    sel_set = set(selected)
    children: dict[str | None, list[str]] = defaultdict(list)
    for name in sorted(selected):
        proto = shapes[name].get("proto")
        parent = proto if proto in sel_set and proto != name else None
        children[parent].append(name)

    ordered: list[str] = []
    euler: dict[str, tuple[int, int]] = {}
    counter = [BRAND_BASE]

    def dfs(node: str):
        bid = counter[0]
        counter[0] += 1
        ordered.append(node)
        for ch in children.get(node, []):
            dfs(ch)
        euler[node] = (bid, counter[0] - 1)

    for root in children.get(None, []):
        dfs(root)

    # Guard against any cycle in unexpected truth data
    if len(ordered) != len(selected):
        missing = sorted(sel_set - set(ordered))
        raise RuntimeError(f"Inheritance cycle or orphan detected in truth data: {missing[:10]}")

    return ordered, euler


def emit_member_handler(
    iface: str,
    mname: str,
    kind: str,
    val,
    is_static: bool,
    native_bindings: dict,
) -> str:
    bind_key = f"{iface}.{mname}"
    if bind_key in native_bindings:
        return native_bindings[bind_key]

    p_tag = PROMISE_METHODS.get((iface, mname))
    if kind == "function":
        if p_tag is not None:
            ret = PROMISE_TAG_TO_STUB.get(p_tag, "StubReturn::Undefined")
            return f"MemberHandler::StaticStubPromise({ret})" if is_static else f"MemberHandler::StubPromise({ret})"
        return (
            "MemberHandler::StaticStubSync(StubReturn::Undefined)"
            if is_static
            else "MemberHandler::StubSync(StubReturn::Undefined)"
        )
    if kind == "ro":
        return (
            "MemberHandler::StaticStubSync(StubReturn::Undefined)"
            if is_static
            else "MemberHandler::StubGetter(StubReturn::Undefined)"
        )
    if kind == "rw":
        return (
            "MemberHandler::StaticStubSync(StubReturn::Undefined)"
            if is_static
            else "MemberHandler::StubGetSet(StubReturn::Undefined)"
        )
    if kind == "number":
        if isinstance(val, int) and -(1 << 31) <= val <= (1 << 31) - 1:
            return f"MemberHandler::ConstI32({val})"
        if isinstance(val, (int, float)):
            return f"MemberHandler::ConstF64({float(val)!r}_f64)"
        return "MemberHandler::ConstI32(0)"
    if kind == "string":
        s = val if isinstance(val, str) else ""
        return f"MemberHandler::ConstStr({rust_str(s)})"
    return "MemberHandler::StubGetter(StubReturn::Undefined)"


def generate(mode_override: str | None = None):
    shapes = json.load(open(SHAPE_157, "r", encoding="utf-8"))
    winorder = json.load(open(WINORDER_157, "r", encoding="utf-8"))
    cfg = tomllib.loads(open(BINDINGS_TOML, "r", encoding="utf-8").read())

    scope_cfg = cfg.get("scope", {})
    mode = mode_override or scope_cfg.get("mode", "scoped")
    exclude = set(scope_cfg.get("exclude", [])) | ECMASCRIPT_BUILTINS | SEGMENT0_BUILTINS

    all_webidl = [
        name for name, info in shapes.items()
        if isinstance(info, dict) and name not in exclude
    ]
    if mode == "all":
        selected = sorted(all_webidl)
    else:
        wanted = set(scope_cfg.get("interfaces", []))
        # Pull in ancestor closure so inheritance chains stay self-contained.
        closure = set()
        for name in wanted:
            cur = name
            while cur and cur in shapes and cur not in exclude and cur not in closure:
                closure.add(cur)
                cur = shapes[cur].get("proto")
        selected = sorted(closure)

    ordered, euler = topo_and_euler(selected, shapes)
    iface_index = {name: idx for idx, name in enumerate(ordered)}
    native_bindings = cfg.get("bindings", {})
    ctor_bindings = cfg.get("ctors", {})
    internal_fields_cfg = cfg.get("internal_fields", {})

    members_lines: list[str] = []
    ifaces_lines: list[str] = []
    brand_lines: list[str] = []

    stats = {
        "interfaces": len(ordered),
        "proto_members": 0,
        "static_members": 0,
        "promise_stubs": 0,
        "native_bound": 0,
        "consts": 0,
    }

    member_cursor = 0
    for ii, name in enumerate(ordered):
        info = shapes[name]
        bid, sub_end = euler[name]
        brand_lines.append(
            f"    pub const {rust_const_ident(name)}: (u16, u16) = ({bid}, {sub_end});"
        )

        proto = info.get("proto")
        parent_expr = f"Some({iface_index[proto]})" if proto in iface_index else "None"

        # Prototype members in exact Chrome 157 order
        proto_start = member_cursor
        kinds = info.get("kinds") or {}
        vals = info.get("vals") or {}
        for mname in info.get("order") or []:
            if mname == "constructor":
                continue
            kstr = kinds.get(mname)
            if not kstr:
                continue
            kind, arity, fstr = parse_kind(kstr)
            handler = emit_member_handler(name, mname, kind, vals.get(mname), False, native_bindings)
            if "StubPromise" in handler:
                stats["promise_stubs"] += 1
            if "Native" in handler:
                stats["native_bound"] += 1
            if "Const" in handler:
                stats["consts"] += 1
            attrs = parse_flags(fstr)
            members_lines.append(
                f"    MemberDesc {{ iface_id: {ii}, key: MemberKey::Str({rust_str(mname)}), "
                f"attrs: {attrs}, arity: {min(arity, 255)}, handler: {handler} }},"
            )
            member_cursor += 1
            stats["proto_members"] += 1

        # Well-known symbols (excluding default Symbol.toStringTag which install.rs adds)
        symdesc = info.get("symdesc") or {}
        has_default_tag = False
        for sym in info.get("syms") or []:
            if sym == "Symbol(Symbol.toStringTag)":
                sd = symdesc.get(sym, {})
                if sd.get("v") == name and sd.get("f") == "-c-":
                    has_default_tag = True
                    continue
            if sym not in SYMBOL_MAP:
                continue
            sd = symdesc.get(sym, {})
            fstr = sd.get("f", "ecw")
            sk = sd.get("k", "")
            attrs = parse_flags(fstr)
            sym_expr = SYMBOL_MAP[sym]
            if sym == "Symbol(Symbol.iterator)" and "entries" in kinds:
                # Look up entries index within this interface's proto_members
                order_no_ctor = [x for x in (info.get("order") or []) if x != "constructor" and x in kinds]
                ent_offset = order_no_ctor.index("entries")
                handler = f"MemberHandler::Alias({proto_start + ent_offset})"
            elif sk == "str":
                handler = f"MemberHandler::ConstStr({rust_str(sd.get('v', ''))})"
            else:
                handler = "MemberHandler::StubSync(StubReturn::Undefined)"
            members_lines.append(
                f"    MemberDesc {{ iface_id: {ii}, key: MemberKey::Symbol({sym_expr}), "
                f"attrs: {attrs}, arity: 0, handler: {handler} }},"
            )
            member_cursor += 1
            stats["proto_members"] += 1

        proto_len = member_cursor - proto_start

        # Static members in exact Chrome 157 order
        static_start = member_cursor
        skinds = info.get("skinds") or {}
        svals = info.get("svals") or {}
        for sname in info.get("statics") or []:
            kstr = skinds.get(sname)
            if not kstr:
                continue
            kind, arity, fstr = parse_kind(kstr)
            if kind == "symbol":
                continue
            handler = emit_member_handler(name, sname, kind, svals.get(sname), True, native_bindings)
            if "StubPromise" in handler:
                stats["promise_stubs"] += 1
            if "Native" in handler:
                stats["native_bound"] += 1
            if "Const" in handler:
                stats["consts"] += 1
            attrs = parse_flags(fstr)
            members_lines.append(
                f"    MemberDesc {{ iface_id: {ii}, key: MemberKey::Str({rust_str(sname)}), "
                f"attrs: {attrs}, arity: {min(arity, 255)}, handler: {handler} }},"
            )
            member_cursor += 1
            stats["static_members"] += 1
        static_len = member_cursor - static_start

        ctor_expr = ctor_bindings.get(name, "CtorKind::Illegal")
        nfields = int(internal_fields_cfg.get(name, 2))
        flags_parts = ["IfaceFlags::WINDOW_EXPOSED"]
        if proto == "Error":
            flags_parts.append("IfaceFlags::ERROR_LIKE")
        if not has_default_tag and "Symbol(Symbol.toStringTag)" not in (info.get("syms") or []):
            flags_parts.append("IfaceFlags::NO_DEFAULT_TO_STRING_TAG")
        flags_expr = flags_parts[0]
        for fp in flags_parts[1:]:
            flags_expr = f"{flags_expr}.union({fp})"

        ifaces_lines.append(
            f"    IfaceDesc {{ name: {rust_str(name)}, brand_id: {bid}, subtree_end: {sub_end}, "
            f"parent: {parent_expr}, ctor: {ctor_expr}, internal_fields: {nfields}, "
            f"flags: {flags_expr}, proto_members: ({proto_start}, {proto_len}), "
            f"static_members: ({static_start}, {static_len}), aliases: &[] }},"
        )

    # Window installation order from Chrome 157 truth (filtered to selected interfaces)
    win_entries = []
    seen_win = set()
    for wname in winorder.get("Window", []):
        if wname in iface_index and wname not in seen_win:
            win_entries.append(f"    WindowEntry::Interface({iface_index[wname]}),")
            seen_win.add(wname)
    for name in ordered:
        if name not in seen_win:
            win_entries.append(f"    WindowEntry::Interface({iface_index[name]}),")

    out = [
        "//! GENERATED by `tools/webplatform/gen/gen_webidl_rust.py` from Chrome 157 truth",
        "//! (`shape-audit-truth-157.json`, `winorder-truth-157.json`, `bindings.toml`) — DO NOT EDIT.",
        "//!",
        f"//! Mode: {mode} | Interfaces: {stats['interfaces']} | Proto members: {stats['proto_members']} | "
        f"Statics: {stats['static_members']} | Promise stubs: {stats['promise_stubs']}",
        "",
        "#[allow(unused_imports)]",
        "use diting_runtime::webidl::{",
        "    attr_flags, CtorKind, IfaceDesc, IfaceFlags, MemberDesc, MemberHandler, MemberKey, StubReturn,",
        "    WebIdlRegistry, WellKnownSymbol, WindowEntry,",
        "};",
        "",
        "/// Compile-time `(brand_id, subtree_end)` Euler intervals for O(1) brand checks.",
        "#[allow(dead_code)]",
        "#[rustfmt::skip]",
        "pub mod brand {",
        *brand_lines,
        "}",
        "",
        "#[rustfmt::skip]",
        "const MEMBERS: &[MemberDesc] = &[",
        *members_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const IFACES: &[IfaceDesc] = &[",
        *ifaces_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const WINDOW_ORDER: &[WindowEntry] = &[",
        *win_entries,
        "];",
        "",
        "pub static REGISTRY: WebIdlRegistry = WebIdlRegistry {",
        "    ifaces: IFACES,",
        "    members: MEMBERS,",
        "    window_order: WINDOW_ORDER,",
        "};",
        "",
    ]
    return "\n".join(out), stats


def main():
    args = sys.argv[1:]
    mode_override = None
    report = False
    out_path = DEFAULT_OUT
    i = 0
    while i < len(args):
        if args[i] == "--mode" and i + 1 < len(args):
            mode_override = args[i + 1]
            i += 2
        elif args[i] == "--report":
            report = True
            i += 1
        else:
            out_path = args[i]
            i += 1

    code, stats = generate(mode_override)
    if out_path != "-":
        os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
        with open(out_path, "w", encoding="utf-8") as f:
            f.write(code)
    if report:
        print(json.dumps(stats, indent=2))


if __name__ == "__main__":
    main()
