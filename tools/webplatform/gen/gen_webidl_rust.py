#!/usr/bin/env python3
"""Chrome-157 WebIDL -> Rust static WebIdlRegistry table generator.

Single generator replacing the legacy JS surface/shape/stub patch chain
(docs/WEBIDL-NATIVE-REFACTOR.md Layer 0 -> Layer 2).

Inputs:
  - tools/webplatform/chrome/shape-audit-truth-157.json (exact Chrome 157
    inheritance, member order, kinds, arities, flags, constants, symbols)
  - tools/webplatform/chrome/winorder-truth-157.json (exact Window key order)
  - crates/diting_js/src/webapi/bindings.toml (scope + native Rust bindings)

Outputs:
  - crates/diting_js/src/webapi/tables_gen.rs (compact static Rust tables,
    verified by tools/webplatform/check_fresh.sh)

Usage:
  python3 tools/webplatform/gen/gen_webidl_rust.py [out.rs] [--mode all|hybrid|scoped] [--report]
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
DEFAULT_FINALIZE_OUT = os.path.join(ROOT, "crates", "diting_js", "src", "webapi", "finalize_gen.rs")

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

# WebIDL operations on stub interfaces that return a Promise (204 methods).
# Return-shape tags:
#   'u' -> Promise.resolve(undefined)
#   'f' -> Promise.resolve(false)
#   'a' -> Promise.resolve([])
#   'o' -> Promise.resolve({})
#   'n' -> Promise.resolve(null)
#   'c' -> Promise.resolve({ supported: false })
#   'd' -> Promise.resolve('denied')
#   'x' -> Promise.resolve('unavailable')
#   'r' -> Promise.reject(new DOMException('Not supported.', 'NotSupportedError'))
PROMISE_METHODS = {
    ("AudioDecoder", "flush"): "u",
    ("AudioDecoder", "isConfigSupported"): "c",
    ("AudioEncoder", "flush"): "u",
    ("AudioEncoder", "isConfigSupported"): "c",
    ("VideoDecoder", "flush"): "u",
    ("VideoDecoder", "isConfigSupported"): "c",
    ("VideoEncoder", "flush"): "u",
    ("VideoEncoder", "isConfigSupported"): "c",
    ("ImageDecoder", "decode"): "r",
    ("ImageDecoder", "isTypeSupported"): "f",
    ("BackgroundFetchManager", "fetch"): "r",
    ("BackgroundFetchManager", "get"): "u",
    ("BackgroundFetchManager", "getIds"): "a",
    ("BackgroundFetchRegistration", "abort"): "f",
    ("BackgroundFetchRegistration", "match"): "u",
    ("BackgroundFetchRegistration", "matchAll"): "a",
    ("BarcodeDetector", "detect"): "a",
    ("BarcodeDetector", "getSupportedFormats"): "a",
    ("BeforeInstallPromptEvent", "prompt"): "r",
    ("Bluetooth", "getAvailability"): "f",
    ("Bluetooth", "requestDevice"): "r",
    ("BluetoothRemoteGATTServer", "connect"): "r",
    ("BluetoothRemoteGATTServer", "getPrimaryService"): "r",
    ("BluetoothRemoteGATTServer", "getPrimaryServices"): "a",
    ("BluetoothRemoteGATTService", "getCharacteristic"): "r",
    ("BluetoothRemoteGATTService", "getCharacteristics"): "a",
    ("BluetoothRemoteGATTCharacteristic", "getDescriptor"): "r",
    ("BluetoothRemoteGATTCharacteristic", "getDescriptors"): "a",
    ("BluetoothRemoteGATTCharacteristic", "readValue"): "r",
    ("BluetoothRemoteGATTCharacteristic", "startNotifications"): "r",
    ("BluetoothRemoteGATTCharacteristic", "stopNotifications"): "r",
    ("BluetoothRemoteGATTCharacteristic", "writeValue"): "u",
    ("BluetoothRemoteGATTCharacteristic", "writeValueWithResponse"): "u",
    ("BluetoothRemoteGATTCharacteristic", "writeValueWithoutResponse"): "u",
    ("BluetoothRemoteGATTDescriptor", "readValue"): "r",
    ("BluetoothRemoteGATTDescriptor", "writeValue"): "u",
    ("Cache", "add"): "u",
    ("Cache", "addAll"): "u",
    ("Cache", "delete"): "f",
    ("Cache", "keys"): "a",
    ("Cache", "match"): "u",
    ("Cache", "matchAll"): "a",
    ("Cache", "put"): "u",
    ("CacheStorage", "delete"): "f",
    ("CacheStorage", "has"): "f",
    ("CacheStorage", "keys"): "a",
    ("CacheStorage", "match"): "u",
    ("CacheStorage", "open"): "r",
    ("Clipboard", "read"): "a",
    ("Clipboard", "readText"): "u",
    ("Clipboard", "write"): "u",
    ("Clipboard", "writeText"): "u",
    ("CookieStore", "delete"): "u",
    ("CookieStore", "get"): "n",
    ("CookieStore", "getAll"): "a",
    ("CookieStore", "set"): "u",
    ("CookieStoreManager", "getSubscriptions"): "a",
    ("CookieStoreManager", "subscribe"): "u",
    ("CookieStoreManager", "unsubscribe"): "u",
    ("Credential", "isConditionalMediationAvailable"): "f",
    ("CredentialsContainer", "create"): "n",
    ("CredentialsContainer", "get"): "n",
    ("CredentialsContainer", "preventSilentAccess"): "u",
    ("CredentialsContainer", "store"): "u",
    ("PublicKeyCredential", "getClientCapabilities"): "o",
    ("PublicKeyCredential", "isConditionalMediationAvailable"): "f",
    ("PublicKeyCredential", "isUserVerifyingPlatformAuthenticatorAvailable"): "f",
    ("PublicKeyCredential", "signalAllAcceptedCredentials"): "u",
    ("PublicKeyCredential", "signalCurrentUserDetails"): "u",
    ("PublicKeyCredential", "signalUnknownCredential"): "u",
    ("IdentityCredential", "disconnect"): "u",
    ("DeviceMotionEvent", "requestPermission"): "d",
    ("DeviceOrientationEvent", "requestPermission"): "d",
    ("DocumentPictureInPicture", "requestWindow"): "r",
    ("FileSystemHandle", "isSameEntry"): "f",
    ("FileSystemHandle", "queryPermission"): "d",
    ("FileSystemHandle", "remove"): "u",
    ("FileSystemHandle", "requestPermission"): "d",
    ("FileSystemFileHandle", "createWritable"): "r",
    ("FileSystemFileHandle", "getFile"): "r",
    ("FileSystemFileHandle", "move"): "u",
    ("FileSystemDirectoryHandle", "getDirectoryHandle"): "r",
    ("FileSystemDirectoryHandle", "getFileHandle"): "r",
    ("FileSystemDirectoryHandle", "removeEntry"): "u",
    ("FileSystemDirectoryHandle", "resolve"): "n",
    ("FileSystemWritableFileStream", "seek"): "u",
    ("FileSystemWritableFileStream", "truncate"): "u",
    ("FileSystemWritableFileStream", "write"): "u",
    ("FontData", "blob"): "r",
    ("GPUBuffer", "mapAsync"): "r",
    ("GPUDevice", "createComputePipelineAsync"): "r",
    ("GPUDevice", "createRenderPipelineAsync"): "r",
    ("GPUDevice", "popErrorScope"): "n",
    ("GPUQueue", "onSubmittedWorkDone"): "u",
    ("GPUShaderModule", "getCompilationInfo"): "o",
    ("HID", "getDevices"): "a",
    ("HID", "requestDevice"): "r",
    ("HIDDevice", "close"): "u",
    ("HIDDevice", "forget"): "u",
    ("HIDDevice", "open"): "r",
    ("HIDDevice", "receiveFeatureReport"): "r",
    ("HIDDevice", "sendFeatureReport"): "u",
    ("HIDDevice", "sendReport"): "u",
    ("IdleDetector", "requestPermission"): "d",
    ("IdleDetector", "start"): "r",
    ("ImageCapture", "getPhotoCapabilities"): "o",
    ("ImageCapture", "getPhotoSettings"): "o",
    ("ImageCapture", "grabFrame"): "r",
    ("ImageCapture", "takePhoto"): "r",
    ("Ink", "requestPresenter"): "r",
    ("LanguageDetector", "availability"): "x",
    ("LanguageDetector", "create"): "r",
    ("LanguageDetector", "detect"): "a",
    ("LanguageDetector", "measureInputUsage"): "r",
    ("Summarizer", "availability"): "x",
    ("Summarizer", "create"): "r",
    ("Summarizer", "measureInputUsage"): "r",
    ("Summarizer", "summarize"): "r",
    ("Translator", "availability"): "x",
    ("Translator", "create"): "r",
    ("Translator", "measureInputUsage"): "r",
    ("Translator", "translate"): "r",
    ("LockManager", "query"): "o",
    ("LockManager", "request"): "u",
    ("MediaCapabilities", "decodingInfo"): "c",
    ("MediaCapabilities", "encodingInfo"): "c",
    ("MediaDevices", "enumerateDevices"): "a",
    ("MediaDevices", "getDisplayMedia"): "r",
    ("MediaDevices", "getUserMedia"): "r",
    ("MediaKeySession", "close"): "u",
    ("MediaKeySession", "generateRequest"): "r",
    ("MediaKeySession", "load"): "f",
    ("MediaKeySession", "remove"): "u",
    ("MediaKeySession", "update"): "u",
    ("MediaKeySystemAccess", "createMediaKeys"): "r",
    ("MediaKeys", "getStatusForPolicy"): "x",
    ("MediaKeys", "setServerCertificate"): "f",
    ("MIDIPort", "close"): "u",
    ("MIDIPort", "open"): "r",
    ("NavigatorLogin", "setStatus"): "u",
    ("NavigatorManagedData", "getManagedConfiguration"): "o",
    ("NavigationPreloadManager", "disable"): "u",
    ("NavigationPreloadManager", "enable"): "u",
    ("NavigationPreloadManager", "getState"): "o",
    ("NavigationPreloadManager", "setHeaderValue"): "u",
    ("PaymentManager", "enableDelegations"): "u",
    ("PaymentRequest", "abort"): "u",
    ("PaymentRequest", "canMakePayment"): "f",
    ("PaymentRequest", "getSecurePaymentConfirmationCapabilities"): "o",
    ("PaymentRequest", "hasEnrolledInstrument"): "f",
    ("PaymentRequest", "securePaymentConfirmationAvailability"): "x",
    ("PaymentRequest", "show"): "r",
    ("PaymentResponse", "complete"): "u",
    ("PaymentResponse", "retry"): "u",
    ("PeriodicSyncManager", "getTags"): "a",
    ("PeriodicSyncManager", "register"): "u",
    ("PeriodicSyncManager", "unregister"): "u",
    ("Permissions", "query"): "r",
    ("PresentationRequest", "getAvailability"): "r",
    ("PresentationRequest", "reconnect"): "r",
    ("PresentationRequest", "start"): "r",
    ("ProtectedAudience", "queryFeatureSupport"): "f",
    ("ScreenOrientation", "lock"): "r",
    ("Serial", "getPorts"): "a",
    ("Serial", "requestPort"): "r",
    ("SerialPort", "close"): "u",
    ("SerialPort", "forget"): "u",
    ("SerialPort", "getSignals"): "o",
    ("SerialPort", "open"): "r",
    ("SerialPort", "setSignals"): "u",
    ("StorageManager", "estimate"): "o",
    ("StorageManager", "getDirectory"): "r",
    ("StorageManager", "persist"): "f",
    ("StorageManager", "persisted"): "f",
    ("SyncManager", "getTags"): "a",
    ("SyncManager", "register"): "u",
    ("USB", "getDevices"): "a",
    ("USB", "requestDevice"): "r",
    ("USBDevice", "claimInterface"): "u",
    ("USBDevice", "clearHalt"): "u",
    ("USBDevice", "close"): "u",
    ("USBDevice", "controlTransferIn"): "r",
    ("USBDevice", "controlTransferOut"): "r",
    ("USBDevice", "forget"): "u",
    ("USBDevice", "isochronousTransferIn"): "r",
    ("USBDevice", "isochronousTransferOut"): "r",
    ("USBDevice", "open"): "r",
    ("USBDevice", "releaseInterface"): "u",
    ("USBDevice", "reset"): "u",
    ("USBDevice", "selectAlternateInterface"): "u",
    ("USBDevice", "selectConfiguration"): "u",
    ("USBDevice", "transferIn"): "r",
    ("USBDevice", "transferOut"): "r",
    ("WakeLock", "request"): "r",
    ("WakeLockSentinel", "release"): "u",
    ("Worklet", "addModule"): "u",
    ("XRSession", "end"): "u",
    ("XRSession", "initiateRoomCapture"): "u",
    ("XRSession", "requestHitTestSource"): "r",
    ("XRSession", "requestHitTestSourceForTransientInput"): "r",
    ("XRSession", "requestLightProbe"): "r",
    ("XRSession", "requestReferenceSpace"): "r",
    ("XRSystem", "isSessionSupported"): "f",
    ("XRSystem", "requestSession"): "r",
}

# Measured Chrome default getter values for no-arg constructible stub interfaces
# (migrated from the retired stub_defaults.js — defaults-truth-157.json).
STUB_DEFAULTS = {
    ("MediaSource", "onsourceclose"): "StubReturn::Null",
    ("MediaSource", "onsourceended"): "StubReturn::Null",
    ("MediaSource", "onsourceopen"): "StubReturn::Null",
    ("CaptureController", "onzoomlevelchange"): "StubReturn::Null",
    ("CaptureController", "zoomLevel"): "StubReturn::Null",
    ("CloseWatcher", "oncancel"): "StubReturn::Null",
    ("CloseWatcher", "onclose"): "StubReturn::Null",
    ("Highlight", "priority"): "StubReturn::Zero",
    ("Highlight", "size"): "StubReturn::Zero",
    ("Highlight", "type"): 'StubReturn::Str("highlight")',
    ("IdentityCredentialError", "code"): "StubReturn::EmptyStr",
    ("IdentityCredentialError", "error"): "StubReturn::EmptyStr",
    ("IdentityCredentialError", "url"): "StubReturn::EmptyStr",
    ("IdleDetector", "onchange"): "StubReturn::Null",
    ("IdleDetector", "screenState"): "StubReturn::Null",
    ("IdleDetector", "userState"): "StubReturn::Null",
    ("Origin", "opaque"): "StubReturn::True",
    ("QuotaExceededError", "quota"): "StubReturn::Null",
    ("QuotaExceededError", "requested"): "StubReturn::Null",
    ("ScrollTimeline", "axis"): 'StubReturn::Str("block")',
    ("ViewTimeline", "endOffset"): "StubReturn::Null",
    ("ViewTimeline", "startOffset"): "StubReturn::Null",
    ("ViewTimeline", "subject"): "StubReturn::Null",
    ("WebSocketError", "closeCode"): "StubReturn::Null",
    ("WebSocketError", "reason"): "StubReturn::EmptyStr",
    ("WebTransportError", "source"): 'StubReturn::Str("stream")',
    ("WebTransportError", "streamErrorCode"): "StubReturn::Null",
}

PROMISE_TAG_TO_STUB = {
    "u": "StubReturn::Undefined",
    "f": "StubReturn::False",
    "a": "StubReturn::EmptyArray",
    "o": "StubReturn::EmptyObject",
    "n": "StubReturn::Null",
    "c": "StubReturn::SupportedFalse",
    "d": 'StubReturn::Str("denied")',
    "x": 'StubReturn::Str("unavailable")',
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
        default_ret = STUB_DEFAULTS.get((iface, mname), "StubReturn::Undefined")
        return (
            f"MemberHandler::StaticStubGetter({default_ret})"
            if is_static
            else f"MemberHandler::StubGetter({default_ret})"
        )
    if kind == "rw":
        default_ret = STUB_DEFAULTS.get((iface, mname), "StubReturn::Undefined")
        return (
            f"MemberHandler::StaticStubGetter({default_ret})"
            if is_static
            else f"MemberHandler::StubGetSet({default_ret})"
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
    mode = mode_override or scope_cfg.get("mode", "hybrid")
    exclude = set(scope_cfg.get("exclude", [])) | ECMASCRIPT_BUILTINS | SEGMENT0_BUILTINS

    all_webidl = [
        name for name, info in shapes.items()
        if isinstance(info, dict) and name not in exclude
    ]
    patch_set: set[str] = set()
    if mode == "all":
        selected = sorted(all_webidl)
    elif mode == "hybrid":
        native_wanted = set(scope_cfg.get("native_interfaces", []))
        patch_wanted = set(scope_cfg.get("patch_interfaces", []))
        # Native interfaces need ancestor closure; patch-only interfaces are
        # filled onto already-existing JS prototypes.
        native_closure = set()
        for name in native_wanted:
            cur = name
            while cur and cur in shapes and cur not in exclude and cur not in native_closure:
                native_closure.add(cur)
                cur = shapes[cur].get("proto")
        patch_set = (patch_wanted - native_closure) - exclude
        selected = sorted((native_closure | patch_set) & set(shapes.keys()))
    else:
        wanted = set(scope_cfg.get("interfaces", []))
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
        "native_interfaces": len(ordered) - len(patch_set),
        "patch_interfaces": len(patch_set),
        "proto_members": 0,
        "static_members": 0,
        "promise_stubs": 0,
        "stub_defaults": 0,
        "native_bound": 0,
        "consts": 0,
    }

    member_cursor = 0
    for ii, name in enumerate(ordered):
        info = shapes[name]
        is_patch_only = name in patch_set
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
            if (name, mname) in STUB_DEFAULTS:
                stats["stub_defaults"] += 1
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

        # Well-known symbols (for full-native interfaces; sym_fix handles legacy JS until B4)
        symdesc = info.get("symdesc") or {}
        has_default_tag = False
        if not is_patch_only:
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
        if is_patch_only:
            flags_expr = "IfaceFlags::PATCH_MISSING_ONLY"
        else:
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

    # Window installation order from Chrome 157 truth (only full-native interfaces)
    win_entries = []
    seen_win = set()
    win_raw = winorder.get("Window")
    win_names = win_raw.get("names", []) if isinstance(win_raw, dict) else (win_raw or [])
    for wname in win_names:
        if wname in iface_index and wname not in patch_set and wname not in seen_win:
            win_entries.append(f"    WindowEntry::Interface({iface_index[wname]}),")
            seen_win.add(wname)
    for name in ordered:
        if name not in patch_set and name not in seen_win:
            win_entries.append(f"    WindowEntry::Interface({iface_index[name]}),")

    out = [
        "// GENERATED by `tools/webplatform/gen/gen_webidl_rust.py` from Chrome 157 truth",
        "// (`shape-audit-truth-157.json`, `winorder-truth-157.json`, `bindings.toml`) — DO NOT EDIT.",
        f"// Mode: {mode} | Interfaces: {stats['interfaces']} (native={stats['native_interfaces']}, patch={stats['patch_interfaces']}) | "
        f"Proto: {stats['proto_members']} | Statics: {stats['static_members']} | Promise stubs: {stats['promise_stubs']} | Defaults: {stats['stub_defaults']}",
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


def generate_finalize():
    """Generate crates/diting_js/src/webapi/finalize_gen.rs directly from
    shape-audit-truth-157.json and winorder-truth-157.json (replaces
    sym_fix.js, shape_fix.js, and window_order.js with zero diff captures)."""
    shapes = json.load(open(SHAPE_157, "r", encoding="utf-8"))
    winorder = json.load(open(WINORDER_157, "r", encoding="utf-8"))

    sym_lines: list[str] = []
    shape_lines: list[str] = []

    for name in sorted(shapes.keys()):
        info = shapes[name]
        if not isinstance(info, dict):
            continue

        # ---- Symbol spec (replaces sym_fix.js) ----
        syms = info.get("syms") or []
        symdesc = info.get("symdesc") or {}
        rm_tag = "Symbol(Symbol.toStringTag)" not in syms
        add_items: list[str] = []
        for s in syms:
            if s not in SYMBOL_MAP:
                continue
            d = symdesc.get(s) or {}
            k = d.get("k")
            fl = parse_flags(d.get("f", "-c-"))
            val_expr = None
            if k == "str" and isinstance(d.get("v"), str):
                val_expr = f"SymAddVal::Str({rust_str(d['v'])})"
            elif k == "fn" and isinstance(d.get("ref"), str) and d["ref"]:
                if d["ref"] == "Array.values":
                    val_expr = "SymAddVal::ArrayValues"
                else:
                    val_expr = f"SymAddVal::ProtoMethod({rust_str(d['ref'])})"
            elif k == "obj" and isinstance(d.get("keys"), list):
                ks = ", ".join(rust_str(x) for x in d["keys"])
                val_expr = f"SymAddVal::Unscopables(&[{ks}])"
            if val_expr is not None:
                add_items.append(
                    f"SymAddSpec {{ sym: {SYMBOL_MAP[s]}, val: {val_expr}, flags: {fl} }}"
                )
        order_items = [SYMBOL_MAP[s] for s in syms if s in SYMBOL_MAP]
        if rm_tag or add_items or len(order_items) > 1:
            sym_lines.append(
                f"    SymIfaceSpec {{ name: {rust_str(name)}, remove_to_string_tag: "
                f"{'true' if rm_tag else 'false'}, add: &[{', '.join(add_items)}], "
                f"order: &[{', '.join(order_items)}] }},"
            )

        # ---- Shape spec (replaces shape_fix.js) ----
        proto_order = info.get("order") or []
        static_order = info.get("statics") or []
        kinds = info.get("kinds") or {}
        skinds = info.get("skinds") or {}

        def shape_member_list(mnames, kdict, skip_ctor: bool):
            res = []
            for m in mnames:
                if skip_ctor and m == "constructor":
                    continue
                kstr = kdict.get(m)
                if not kstr or kstr == "err":
                    continue
                head, arity, fstr = parse_kind(kstr)
                if head in ("ro", "rw"):
                    sk = "ShapeKind::Acc"
                    ar = -1
                elif head == "function":
                    sk = "ShapeKind::Fn"
                    ar = arity
                elif head == "number":
                    sk = "ShapeKind::Number"
                    ar = -1
                elif head == "string":
                    sk = "ShapeKind::String"
                    ar = -1
                else:
                    continue
                res.append(
                    f"ShapeMemberSpec {{ name: {rust_str(m)}, kind: {sk}, arity: {ar}, flags: {parse_flags(fstr)} }}"
                )
            return res

        pm = shape_member_list(proto_order, kinds, True)
        sm = shape_member_list(static_order, skinds, False)
        po = ", ".join(rust_str(x) for x in proto_order)
        so = ", ".join(rust_str(x) for x in static_order)
        ctor_len = int(info.get("len", -1)) if isinstance(info.get("len"), int) else -1
        shape_lines.append(
            f"    ShapeIfaceSpec {{ name: {rust_str(name)}, ctor_len: {ctor_len}, "
            f"proto_order: &[{po}], static_order: &[{so}], "
            f"proto_members: &[{', '.join(pm)}], static_members: &[{', '.join(sm)}] }},"
        )

    win_raw = winorder.get("Window")
    win_keys = win_raw.get("names", []) if isinstance(win_raw, dict) else (win_raw or [])
    win_lines = [f"    {rust_str(k)}," for k in win_keys]

    out = [
        "// GENERATED by `tools/webplatform/gen/gen_webidl_rust.py --finalize` from Chrome 157 truth",
        "// (`shape-audit-truth-157.json`, `winorder-truth-157.json`) — DO NOT EDIT.",
        f"// Syms: {len(sym_lines)} | Shapes: {len(shape_lines)} | Window keys: {len(win_keys)}",
        "",
        "#[allow(unused_imports)]",
        "use diting_runtime::webidl::{",
        "    attr_flags, ShapeIfaceSpec, ShapeKind, ShapeMemberSpec, SurfaceFinalize, SymAddSpec, SymAddVal,",
        "    SymIfaceSpec, WellKnownSymbol,",
        "};",
        "",
        "#[rustfmt::skip]",
        "const SYM_SPECS: &[SymIfaceSpec] = &[",
        *sym_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const SHAPE_SPECS: &[ShapeIfaceSpec] = &[",
        *shape_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "pub const WINDOW_ORDER: &[&str] = &[",
        *win_lines,
        "];",
        "",
        "pub static FINALIZE: SurfaceFinalize = SurfaceFinalize {",
        "    syms: SYM_SPECS,",
        "    shapes: SHAPE_SPECS,",
        "    window_order: WINDOW_ORDER,",
        "};",
        "",
    ]
    return "\n".join(out), {
        "sym_ifaces": len(sym_lines),
        "shape_ifaces": len(shape_lines),
        "window_keys": len(win_keys),
    }


def main():
    args = sys.argv[1:]
    mode_override = None
    report = False
    out_path = DEFAULT_OUT
    finalize_only = None
    explicit_out = False
    i = 0
    while i < len(args):
        if args[i] == "--mode" and i + 1 < len(args):
            mode_override = args[i + 1]
            i += 2
        elif args[i] == "--finalize":
            if i + 1 < len(args) and not args[i + 1].startswith("--"):
                finalize_only = args[i + 1]
                i += 2
            else:
                finalize_only = DEFAULT_FINALIZE_OUT
                i += 1
        elif args[i] == "--report":
            report = True
            i += 1
        else:
            out_path = args[i]
            explicit_out = True
            i += 1

    if finalize_only is not None:
        fcode, fstats = generate_finalize()
        if finalize_only != "-":
            os.makedirs(os.path.dirname(os.path.abspath(finalize_only)), exist_ok=True)
            with open(finalize_only, "w", encoding="utf-8") as f:
                f.write(fcode)
        if report:
            print(json.dumps(fstats, indent=2))
        return

    code, stats = generate(mode_override)
    if out_path != "-":
        os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
        with open(out_path, "w", encoding="utf-8") as f:
            f.write(code)
    # When run with default paths (no explicit out path), regenerate finalize_gen.rs too.
    if not explicit_out and mode_override is None:
        fcode, fstats = generate_finalize()
        with open(DEFAULT_FINALIZE_OUT, "w", encoding="utf-8") as f:
            f.write(fcode)
        stats["finalize"] = fstats
    if report:
        print(json.dumps(stats, indent=2))


if __name__ == "__main__":
    main()
