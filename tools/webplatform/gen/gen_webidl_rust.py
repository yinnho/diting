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
LADDERS_157 = os.path.join(WP, "chrome", "ladders-truth-157.json")
LADDERS_INST_157 = os.path.join(WP, "chrome", "ladders-inst-truth-157.json")
JS_DIR = os.path.join(ROOT, "crates", "diting_js", "js")
BINDINGS_TOML = os.path.join(ROOT, "crates", "diting_js", "src", "webapi", "bindings.toml")
DEFAULT_OUT = os.path.join(ROOT, "crates", "diting_js", "src", "webapi", "tables_gen.rs")
DEFAULT_FINALIZE_OUT = os.path.join(ROOT, "crates", "diting_js", "src", "webapi", "finalize_gen.rs")
DEFAULT_REFLECT_OUT = os.path.join(ROOT, "crates", "diting_js", "src", "webapi", "reflect_gen.rs")
DEFAULT_EXTRAS_OUT = os.path.join(ROOT, "crates", "diting_js", "src", "webapi", "extras_gen.rs")
HTMLREFLECT_TRUTH_157 = os.path.join(WP, "chrome", "htmlreflect-truth-157.json")
CANVAS_BLANK_CONSTS = os.path.join(WP, "chrome", "xhs-chrome-blank-consts.json")
WEBGL_EXT_157 = os.path.join(WP, "chrome", "webgl-ext-truth-157.json")
WEBGL_EXT_157_METAL = os.path.join(WP, "chrome", "webgl-ext-truth-157-metal.json")
SVG_FILTERS_157 = os.path.join(WP, "chrome", "svg-filters-truth-157.json")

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
                val_expr = f"V::Str({rust_str(d['v'])})"
            elif k == "fn" and isinstance(d.get("ref"), str) and d["ref"]:
                if d["ref"] == "Array.values":
                    val_expr = "V::ArrayValues"
                else:
                    val_expr = f"V::ProtoMethod({rust_str(d['ref'])})"
            elif k == "obj" and isinstance(d.get("keys"), list):
                ks = ", ".join(rust_str(x) for x in d["keys"])
                val_expr = f"V::Unscopables(&[{ks}])"
            if val_expr is not None:
                add_items.append(f"sa({SYMBOL_MAP[s].replace('WellKnownSymbol::', 'W::')}, {val_expr}, {fl.replace('attr_flags::', 'F::')})")
        order_items = [SYMBOL_MAP[s].replace("WellKnownSymbol::", "W::") for s in syms if s in SYMBOL_MAP]
        if rm_tag or add_items or len(order_items) > 1:
            sym_lines.append(
                f"    si({rust_str(name)}, {'true' if rm_tag else 'false'}, "
                f"&[{', '.join(add_items)}], &[{', '.join(order_items)}]),"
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
                    sk = "K::Acc"
                    ar = -1
                elif head == "function":
                    sk = "K::Fn"
                    ar = arity
                elif head == "number":
                    sk = "K::Number"
                    ar = -1
                elif head == "string":
                    sk = "K::String"
                    ar = -1
                else:
                    continue
                fl = parse_flags(fstr).replace("attr_flags::", "F::")
                res.append(f"sm({rust_str(m)}, {sk}, {ar}, {fl})")
            return res

        pm = shape_member_list(proto_order, kinds, True)
        sm = shape_member_list(static_order, skinds, False)
        po = ", ".join(rust_str(x) for x in proto_order)
        so = ", ".join(rust_str(x) for x in static_order)
        ctor_len = int(info.get("len", -1)) if isinstance(info.get("len"), int) else -1
        shape_lines.append(
            f"    sh({rust_str(name)}, {ctor_len}, &[{po}], &[{so}], "
            f"&[{', '.join(pm)}], &[{', '.join(sm)}]),"
        )

    win_raw = winorder.get("Window")
    win_keys = win_raw.get("names", []) if isinstance(win_raw, dict) else (win_raw or [])
    win_lines = [f"    {rust_str(k)}," for k in win_keys]

    # ---- Engine-internal `_x` names (replaces internal_names.js) ----
    skip_js = {
        "platform_bundle.js",
        "shape_fix.js",
        "stub_members.js",
        "sym_fix.js",
        "internal_names.js",
        "mixin_fix.js",
    }
    inames: set[str] = set()
    rx1 = re.compile(r"\bthis\.(_[A-Za-z0-9_]+)\b")
    rx2 = re.compile(r"(?:\b\w+|\])\.(_[A-Za-z][A-Za-z0-9_]*)\s*=[^=]")
    rx3 = re.compile(r"""__def\s*\([^,]+,\s*['"](_[A-Za-z0-9_]+)['"]""")
    for fn in sorted(os.listdir(JS_DIR)):
        if not fn.endswith(".js") or fn in skip_js:
            continue
        src = open(os.path.join(JS_DIR, fn), encoding="utf-8").read()
        inames.update(rx1.findall(src))
        inames.update(rx2.findall(src))
        inames.update(rx3.findall(src))
    plat_dir = os.path.join(JS_DIR, "platform")
    if os.path.isdir(plat_dir):
        for root, _, files in os.walk(plat_dir):
            for fn in sorted(files):
                if fn.endswith(".js"):
                    src = open(os.path.join(root, fn), encoding="utf-8").read()
                    inames.update(rx1.findall(src))
                    inames.update(rx3.findall(src))
    # ---- Hide-priv prototype accessors (replaces hide_priv.js + hide_priv_extra.json) ----
    hide_priv_data = [
        ("AbortSignal", ["_reason"]),
        ("AbstractRange", ["_ec", "_eo", "_sc", "_so"]),
        ("Attr", ["_v"]),
        ("Blob", ["_bytes"]),
        ("BroadcastChannel", ["_closed"]),
        ("CSSStyleSheet", ["_disabled", "_href", "_key", "_media", "_ownerNode", "_parentStyleSheet", "_rules", "_title", "_type"]),
        ("CanvasRenderingContext2D", ["_buf", "_clipMask", "_h", "_m", "_path2d", "_stateStack", "_w"]),
        ("DocumentFragment", ["_fragmentContext"]),
        ("DocumentType", ["_name", "_publicId", "_systemId"]),
        ("EventTarget", ["_aborted", "_lbox"]),
        ("FormData", ["_d"]),
        ("HTMLDivElement", ["_dataset"]),
        ("HTMLDocument", ["_selection"]),
        ("HTMLElement", ["_style"]),
        ("HTMLInputElement", ["__onHandlers", "_lname"]),
        ("HTMLTemplateElement", ["_templateContent"]),
        ("MediaQueryList", ["_change", "_last", "_q"]),
        ("MessagePort", ["_closed", "_deliver", "_listeners", "_onmessage", "_onmessageerror", "_other", "_pending", "_queue", "_started"]),
        ("MutationObserver", ["_callback", "_records", "_targets"]),
        ("Node", ["_nid", "_ownerDocument"]),
        ("Path2D", ["_cur", "_cx", "_cy", "_lc", "_lct", "_subs", "_sx", "_sy"]),
        ("PerformanceEntry", ["_peDetail", "_peDur", "_peName", "_peStart", "_peType"]),
        ("PerformanceNavigationTiming", ["_prt"]),
        ("PerformanceObserver", ["_cb", "_queue", "_types"]),
        ("ProcessingInstruction", ["_target"]),
        ("RTCPeerConnection", ["__cfg", "__closed", "__host", "__on", "__port", "__pwd", "__rtc", "__ufrag"]),
        ("ReadableStream", ["_closed", "_controller", "_errored", "_locked", "_pendingReads", "_pullBusy", "_queue", "_source"]),
        ("ResizeObserver", ["_callback", "_connected", "_fireCount", "_targets"]),
        ("SVGElement", ["_style"]),
        ("SVGRectElement", ["_style"]),
        ("Selection", ["_direction", "_doc", "_range"]),
        ("ShadowRoot", ["_clonable", "_delegatesFocus", "_host", "_mode", "_serializable", "_slotAssignment"]),
        ("TextDecoder", ["_bomChecked", "_pending"]),
        ("URL", ["_c", "_sp"]),
        ("URLSearchParams", ["_p", "_url"]),
        ("WebSocket", ["_id", "_sendQueue", "_terminal"]),
        ("WritableStream", ["_controller", "_locked", "_sink"]),
        ("XMLHttpRequest", ["_headers", "_method", "_responseHeaders", "_timedOut", "_timeoutTimer", "_url"]),
    ]
    for _, vs in hide_priv_data:
        inames.update(vs)
    # Native Rust own-property slots set by migrated WebIDL/DOM modules whose JS
    # sources (`web_api_gaps.js`, `htmlelem.js`, `domcore.js`, `bootstrap.js`) are retired.
    inames.update([
        "_id", "_name", "_password", "_type", "_lim", "_u", "_v",
        "_onchange", "_timestamp", "_ctx", "_ctxType", "_glCtx", "_subs",
        "_buf", "_parseColor", "_resize",
        "__diting_impl", "__inlineHandlerCache", "_adoptedStyleSheets", "_classList", "_contentType",
        "_currentTime", "_dialogCancelFiring", "_dialogModal", "_ditingClickInProgress",
        "_docType", "_doctype", "_domainOverride", "_iframeDoc", "_iframeLoadSeq",
        "_iframeLoadUrl", "_iframeWin", "_iframeXWin", "_internalsAttached",
        "_mediaCurrentSrc", "_mediaDuration", "_mediaMetaToken", "_mediaNetworkState",
        "_mediaReadyState", "_mediaSource", "_ns", "_onloadend", "_playbackRate",
        "_playing", "_popoverState", "_ps", "_relList", "_returnValue",
        "_scrollSuppress", "_selected", "_shadowRoot", "_videoH", "_videoW",
        "_writeAnchorNid", "_writeAnchorScript", "_writeStreamOpen", "_x",
    ])
    internal_names = sorted(n for n in inames if len(n) > 1)
    internal_lines = [f"    {rust_str(n)}," for n in internal_names]
    hide_priv_lines = [
        f"    pl({rust_str(k)}, &[{', '.join(rust_str(x) for x in vs)}]),"
        for k, vs in hide_priv_data
    ]

    # ---- Lift-own prototype accessors (replaces lift_own.js) ----
    lift_rw_data = [
        ("SourceBuffer", ["mode", "timestampOffset", "appendWindowStart", "appendWindowEnd"]),
        ("OffscreenCanvas", ["width", "height"]),
        ("MediaQueryList", ["onchange"]),
        ("Image", ["width", "height", "src"]),
        ("RTCPeerConnection", ["onicecandidate", "onicegatheringstatechange", "onsignalingstatechange", "onconnectionstatechange"]),
        ("HTMLOptionElement", ["text"]),
        ("XMLHttpRequest", ["responseType", "timeout", "withCredentials"]),
        ("CanvasRenderingContext2D", ["fillStyle", "strokeStyle", "lineWidth", "font", "textAlign", "textBaseline", "globalAlpha", "globalCompositeOperation"]),
        ("SpeechSynthesisUtterance", ["text", "lang", "rate", "pitch", "volume"]),
        ("TreeWalker", ["currentNode"]),
        ("Attr", ["value"]),
    ]
    lift_ro_data = [
        ("SourceBuffer", ["updating"]),
        ("SharedWorker", ["port"]),
        ("MediaSource", ["sourceBuffers", "activeSourceBuffers"]),
        ("TextDecoderStream", ["readable", "writable", "encoding", "fatal", "ignoreBOM"]),
        ("TextEncoderStream", ["readable", "writable"]),
        ("RTCError", ["errorDetail", "sdpLineNumber", "httpRequestStatusCode", "sctpCauseCode", "receivedAlert", "sentAlert"]),
        ("GPU", ["wgslLanguageFeatures"]),
        ("ImageBitmap", ["width", "height"]),
        ("CryptoKey", ["type", "extractable", "algorithm", "usages"]),
        ("WebSocketStream", ["url", "opened", "closed"]),
        ("MediaQueryList", ["matches", "media"]),
        ("TextMetrics", ["width", "actualBoundingBoxAscent", "actualBoundingBoxDescent", "actualBoundingBoxLeft", "actualBoundingBoxRight"]),
        ("Image", ["complete", "naturalWidth", "naturalHeight"]),
        ("RTCPeerConnection", ["localDescription", "remoteDescription", "iceConnectionState", "iceGatheringState", "signalingState", "connectionState"]),
        ("CSSStyleSheet", ["cssRules", "ownerRule"]),
        ("XMLHttpRequest", ["readyState", "status", "statusText", "responseText", "responseXML", "responseURL", "response", "upload"]),
        ("CanvasRenderingContext2D", ["canvas"]),
        ("TextDecoder", ["encoding", "fatal", "ignoreBOM"]),
        ("TreeWalker", ["root", "whatToShow", "filter"]),
        ("NodeIterator", ["root", "referenceNode", "pointerBeforeReferenceNode", "whatToShow", "filter"]),
        ("Touch", ["identifier", "target", "clientX", "clientY", "screenX", "screenY", "pageX", "pageY", "radiusX", "radiusY", "rotationAngle", "force"]),
        ("MediaStream", ["id", "active"]),
        ("AbortController", ["signal"]),
        ("MessageChannel", ["port1", "port2"]),
        ("TransformStream", ["readable", "writable"]),
        ("CompressionStream", ["readable", "writable"]),
        ("DecompressionStream", ["readable", "writable"]),
        ("Blob", ["size", "type"]),
        ("File", ["name", "lastModified"]),
        ("ImageData", ["width", "height"]),
        ("Attr", ["name", "localName", "namespaceURI", "prefix", "ownerElement", "specified"]),
    ]
    lift_rw_lines = [
        f"    pl({rust_str(k)}, &[{', '.join(rust_str(x) for x in vs)}]),"
        for k, vs in lift_rw_data
    ]
    lift_ro_lines = [
        f"    pl({rust_str(k)}, &[{', '.join(rust_str(x) for x in vs)}]),"
        for k, vs in lift_ro_data
    ]

    # ---- Method required-argument ladders (replaces method_ladders.js + gen_method_ladders.py) ----
    sync_lad: dict[str, dict[str, int]] = {}
    prom_lad: dict[str, dict[str, int]] = {}
    for p in (LADDERS_157, LADDERS_INST_157):
        raw = json.load(open(p, "r", encoding="utf-8"))
        for k, v in raw["sync"].items():
            sync_lad.setdefault(k, {}).update(v)
        for k, v in raw["promise"].items():
            prom_lad.setdefault(k, {}).update(v)
    ladder_lines: list[str] = []
    for iface in sorted(sync_lad.keys()):
        for m in sorted(sync_lad[iface].keys()):
            n = int(sync_lad[iface][m])
            ladder_lines.append(f"    ml({rust_str(iface)}, {rust_str(m)}, {n}, false),")
    for iface in sorted(prom_lad.keys()):
        for m in sorted(prom_lad[iface].keys()):
            n = int(prom_lad[iface][m])
            ladder_lines.append(f"    ml({rust_str(iface)}, {rust_str(m)}, {n}, true),")

    # ---- Global surface tables (replaces global_surface.js + gen_globals_surface.py) ----
    chrome_dir = os.path.join(WP, "chrome")
    fp_shapes = json.load(open(os.path.join(chrome_dir, "fp-chrome-shapes.json"), encoding="utf-8"))
    fp_objflags = json.load(open(os.path.join(chrome_dir, "fp-chrome-objflags.json"), encoding="utf-8"))
    fp_winkeys = json.load(open(os.path.join(chrome_dir, "fp-chrome-winkeys-example.json"), encoding="utf-8"))
    et_truth = json.load(open(os.path.join(chrome_dir, "eventtarget-chain-truth-157.json"), encoding="utf-8"))
    fp_missing = json.load(open(os.path.join(chrome_dir, "fp-winkeys-diff.json"), encoding="utf-8"))["missing"]

    def fp_kind(v):
        t = v["t"]
        if t == "function":
            c = v.get("ctor")
            if c == "ok":
                return "ok"
            if c and "not a constructor" in c:
                return "method"
            return "throw"
        return t

    groups: dict[str, list[str]] = {"throw": [], "ok": [], "method": [], "object": [], "boolean": [], "undefined": []}
    for name in fp_missing:
        if len(name) <= 1:
            continue
        groups[fp_kind(fp_shapes[name])].append(name)
    for g in groups.values():
        g.sort()

    cssmath_names = {
        "CSSMathClamp", "CSSMathInvert", "CSSMathMax", "CSSMathMin",
        "CSSMathNegate", "CSSMathProduct", "CSSMathSum",
    }
    for n in cssmath_names:
        for k in ("throw", "ok"):
            if n in groups[k]:
                groups[k].remove(n)

    k96_alias = [("webkitURL", "URL"), ("WebKitCSSMatrix", "DOMMatrix")]
    k96_set = {a for a, _ in k96_alias}
    msg145 = {"FeaturePolicy": "Failed to construct 'FeaturePolicy': Illegal constructor"}
    extra_157 = {
        "TrustedHTMLParserOptions": {
            "ln": 0,
            "m": "Failed to construct 'TrustedHTMLParserOptions': Illegal constructor",
        },
    }
    for n, sh_d in extra_157.items():
        fp_shapes.setdefault(n, sh_d)
        if n not in groups["throw"]:
            groups["throw"].append(n)
    groups["throw"].sort()

    throw_lines: list[str] = []
    for n in groups["throw"]:
        if n in cssmath_names or n in k96_set:
            continue
        m = msg145.get(n) or fp_shapes[n].get("m") or "Illegal constructor"
        m = m.rstrip(".") if "Illegal constructor" in m else m
        ln = int(fp_shapes[n].get("ln") or 0)
        throw_lines.append(f"    tc({rust_str(n)}, {ln}, {rust_str(m)}),")

    ok_lines = [
        f"    nl({rust_str(n)}, {int(fp_shapes[n].get('ln') or 0)}),"
        for n in groups["ok"]
    ]
    method_lines = [
        f"    nl({rust_str(n)}, {int(fp_shapes[n].get('ln') or 0)}),"
        for n in groups["method"]
    ]

    etc = et_truth["chains"]
    et_alias: dict[str, str] = {}
    et_chain: list[tuple[str, str]] = []
    for n in sorted(etc):
        ch = etc[n]
        if n == "EventTarget":
            continue
        if ch[0] != n:
            et_alias[n] = ch[0]
            continue
        parent = ch[1]
        if parent != "Object":
            et_chain.append((n, parent))
    et_single: list[tuple[str, str]] = []
    for k, v in sorted(et_truth.items()):
        if not k.startswith("sin.") or v != [True, True, True]:
            continue
        path = k[4:]
        cls = et_truth.get("sincls", {}).get(path)
        if cls:
            et_single.append((path, cls))

    on_set = {n for n in fp_winkeys if n.startswith("on")}
    data_objs: list[str] = []
    acc_objs: list[str] = []
    for n in groups["object"]:
        if n.startswith("on"):
            assert n in on_set, n
            continue
        f = fp_objflags.get(n) or {}
        (data_objs if not f.get("g") else acc_objs).append(n)
    const_table_lines = [f"    {rust_str(n)}," for n in data_objs]
    obj_getter_lines = []
    for n in acc_objs:
        tag = (fp_shapes[n].get("ts") or "").strip() or f"[object {n}]"
        obj_getter_lines.append(f"    ({rust_str(n)}, {rust_str(tag)}),")

    et_names = {n for n, _ in et_chain}
    audit_skip = {
        "SVGElement", "SVGClipPathElement", "SVGSymbolElement", "SVGFEDropShadowElement",
        "PerformanceNavigationTiming", "PerformanceResourceTiming", "PerformanceMark",
        "PerformanceMeasure", "PerformancePaintTiming", "PerformanceServerTiming",
    }
    audit_chain = [
        (n, v["proto"])
        for n, v in sorted(shapes.items())
        if isinstance(v, dict)
        and v.get("proto") not in ("Object", "null", "?", None)
        and n not in et_names
        and n not in audit_skip
        and v["proto"] != n
        and n not in k96_set
    ]
    et_chain_lines = [f"    ({rust_str(n)}, {rust_str(p)})," for n, p in et_chain]
    audit_chain_lines = [f"    ({rust_str(n)}, {rust_str(p)})," for n, p in audit_chain]
    et_alias_lines = [
        f"    ({rust_str(a)}, {rust_str(b)}),"
        for a, b in (sorted(et_alias.items()) + k96_alias)
    ]
    et_single_lines = [f"    ({rust_str(a)}, {rust_str(b)})," for a, b in et_single]

    out = [
        "// GENERATED by `tools/webplatform/gen/gen_webidl_rust.py --finalize` from Chrome 157 truth",
        "// (`shape-audit-truth-157.json`, `winorder-truth-157.json`, `ladders-*-truth-157.json`,",
        "// `fp-chrome-*.json`, `eventtarget-chain-truth-157.json`) — DO NOT EDIT.",
        f"// Syms: {len(sym_lines)} | Shapes: {len(shape_lines)} | Window keys: {len(win_keys)} | Ladders: {len(ladder_lines)} | Surface ctors: {len(throw_lines) + len(ok_lines)}",
        "",
        "#[allow(unused_imports)]",
        "use diting_runtime::webidl::{",
        "    attr_flags as F, GlobalSurfaceSpec, MethodLadderSpec, NamedLenSpec, PropListSpec,",
        "    ShapeIfaceSpec, ShapeKind as K, ShapeMemberSpec, SurfaceFinalize, SymAddSpec, SymAddVal as V,",
        "    SymIfaceSpec, ThrowCtorSpec, WellKnownSymbol as W,",
        "};",
        "",
        "const fn tc(name: &'static str, len: u8, msg: &'static str) -> ThrowCtorSpec {",
        "    ThrowCtorSpec { name, len, msg }",
        "}",
        "const fn nl(name: &'static str, len: u8) -> NamedLenSpec {",
        "    NamedLenSpec { name, len }",
        "}",
        "const fn sa(sym: W, val: V, flags: u8) -> SymAddSpec {",
        "    SymAddSpec { sym, val, flags }",
        "}",
        "const fn si(",
        "    name: &'static str,",
        "    remove_to_string_tag: bool,",
        "    add: &'static [SymAddSpec],",
        "    order: &'static [W],",
        ") -> SymIfaceSpec {",
        "    SymIfaceSpec {",
        "        name,",
        "        remove_to_string_tag,",
        "        add,",
        "        order,",
        "    }",
        "}",
        "const fn sm(name: &'static str, kind: K, arity: i16, flags: u8) -> ShapeMemberSpec {",
        "    ShapeMemberSpec {",
        "        name,",
        "        kind,",
        "        arity,",
        "        flags,",
        "    }",
        "}",
        "const fn sh(",
        "    name: &'static str,",
        "    ctor_len: i16,",
        "    proto_order: &'static [&'static str],",
        "    static_order: &'static [&'static str],",
        "    proto_members: &'static [ShapeMemberSpec],",
        "    static_members: &'static [ShapeMemberSpec],",
        ") -> ShapeIfaceSpec {",
        "    ShapeIfaceSpec {",
        "        name,",
        "        ctor_len,",
        "        proto_order,",
        "        static_order,",
        "        proto_members,",
        "        static_members,",
        "    }",
        "}",
        "const fn pl(iface: &'static str, props: &'static [&'static str]) -> PropListSpec {",
        "    PropListSpec { iface, props }",
        "}",
        "const fn ml(",
        "    iface: &'static str,",
        "    method: &'static str,",
        "    min_args: u8,",
        "    is_promise: bool,",
        ") -> MethodLadderSpec {",
        "    MethodLadderSpec {",
        "        iface,",
        "        method,",
        "        min_args,",
        "        is_promise,",
        "    }",
        "}",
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
        "#[rustfmt::skip]",
        "const INTERNAL_NAMES: &[&str] = &[",
        *internal_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const HIDE_PRIV: &[PropListSpec] = &[",
        *hide_priv_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const LIFT_RW: &[PropListSpec] = &[",
        *lift_rw_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const LIFT_RO: &[PropListSpec] = &[",
        *lift_ro_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const METHOD_LADDERS: &[MethodLadderSpec] = &[",
        *ladder_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const SURF_THROW: &[ThrowCtorSpec] = &[",
        *throw_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const SURF_OK: &[NamedLenSpec] = &[",
        *ok_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const SURF_METHODS: &[NamedLenSpec] = &[",
        *method_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const SURF_CONST_TABLES: &[&str] = &[",
        *const_table_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const SURF_OBJ_GETTERS: &[(&str, &str)] = &[",
        *obj_getter_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const SURF_ET_CHAIN: &[(&str, &str)] = &[",
        *et_chain_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const SURF_AUDIT_CHAIN: &[(&str, &str)] = &[",
        *audit_chain_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const SURF_ET_ALIAS: &[(&str, &str)] = &[",
        *et_alias_lines,
        "];",
        "",
        "#[rustfmt::skip]",
        "const SURF_ET_SINGLETON: &[(&str, &str)] = &[",
        *et_single_lines,
        "];",
        "",
        "pub static SURFACE: GlobalSurfaceSpec = GlobalSurfaceSpec {",
        "    throw_ctors: SURF_THROW,",
        "    ok_ctors: SURF_OK,",
        "    methods: SURF_METHODS,",
        "    const_tables: SURF_CONST_TABLES,",
        "    obj_getters: SURF_OBJ_GETTERS,",
        "    et_chain: SURF_ET_CHAIN,",
        "    audit_chain: SURF_AUDIT_CHAIN,",
        "    et_alias: SURF_ET_ALIAS,",
        "    et_singleton: SURF_ET_SINGLETON,",
        "};",
        "",
        "pub static FINALIZE: SurfaceFinalize = SurfaceFinalize {",
        "    syms: SYM_SPECS,",
        "    shapes: SHAPE_SPECS,",
        "    window_order: WINDOW_ORDER,",
        "    internal_names: INTERNAL_NAMES,",
        "    hide_priv: HIDE_PRIV,",
        "    lift_rw: LIFT_RW,",
        "    lift_ro: LIFT_RO,",
        "    method_ladders: METHOD_LADDERS,",
        "};",
        "",
    ]
    return "\n".join(out), {
        "sym_ifaces": len(sym_lines),
        "shape_ifaces": len(shape_lines),
        "window_keys": len(win_keys),
        "internal_names": len(internal_names),
        "method_ladders": len(ladder_lines),
        "surface_throw": len(throw_lines),
        "surface_ok": len(ok_lines),
        "surface_chains": len(et_chain_lines) + len(audit_chain_lines),
    }


def generate_reflect():
    """Generate crates/diting_js/src/webapi/reflect_gen.rs directly from
    Chrome 157 measured fingerprints (`htmlreflect-truth-157.json` +
    `reflect_classify.py`) — replaces both `gen_reflect_specs.py` and
    `gen_iface.py (patch-reflect)`."""
    sys.path.insert(0, HERE)
    import reflect_classify as RC

    hr = json.load(open(HTMLREFLECT_TRUTH_157, encoding="utf-8"))
    scope_ifaces = [
        i for i in hr["order"]
        if i not in ("HTMLElement", "HTMLImageElement", "HTMLVideoElement", "HTMLMediaElement")
    ]
    staged = {
        ("HTMLAnchorElement", "interestForElement"),
        ("HTMLAreaElement", "interestForElement"),
        ("HTMLIFrameElement", "featurePolicy"),
        ("HTMLIFrameElement", "privateToken"),
        ("HTMLIFrameElement", "adAuctionHeaders"),
        ("HTMLIFrameElement", "browsingTopics"),
    }
    delegate_only = (
        {("HTMLFormElement", "action"), ("HTMLOptionElement", "text")}
        | {
            ("HTMLAnchorElement", n)
            for n in (
                "hash", "host", "hostname", "password", "pathname",
                "port", "protocol", "search", "username", "text",
            )
        }
        | {
            ("HTMLAreaElement", n)
            for n in (
                "hash", "host", "hostname", "password", "pathname",
                "port", "protocol", "search", "username", "origin",
            )
        }
    )
    force_set = (
        {
            ("HTMLFontElement", "size"), ("HTMLHRElement", "size"),
            ("HTMLSourceElement", "sizes"), ("HTMLFormElement", "rel"),
            ("HTMLScriptElement", "htmlFor"), ("HTMLParamElement", "value"),
            ("HTMLFormElement", "method"), ("HTMLBaseElement", "href"),
            ("HTMLStyleElement", "disabled"), ("HTMLTitleElement", "text"),
            ("HTMLFrameElement", "contentDocument"), ("HTMLFrameElement", "contentWindow"),
            ("HTMLObjectElement", "contentDocument"), ("HTMLObjectElement", "contentWindow"),
            ("HTMLFieldSetElement", "type"), ("HTMLOutputElement", "type"),
            ("HTMLSelectElement", "type"), ("HTMLButtonElement", "type"),
            ("HTMLTrackElement", "kind"), ("HTMLTemplateElement", "shadowRootMode"),
            ("HTMLTemplateElement", "htmlFor"),
            ("HTMLTemplateElement", "shadowRootReferenceTarget"),
            ("HTMLOutputElement", "value"), ("HTMLTextAreaElement", "defaultValue"),
            ("HTMLButtonElement", "value"), ("HTMLSelectElement", "size"),
            ("HTMLInputElement", "multiple"), ("HTMLTextAreaElement", "type"),
            ("HTMLInputElement", "height"), ("HTMLInputElement", "width"),
        }
        | {("HTMLMeterElement", n) for n in ("min", "max", "value")}
        | {("HTMLProgressElement", n) for n in ("value", "max")}
    )
    constants = {
        ("HTMLTrackElement", "NONE"): 0,
        ("HTMLTrackElement", "LOADING"): 1,
        ("HTMLTrackElement", "LOADED"): 2,
        ("HTMLTrackElement", "ERROR"): 3,
    }
    const_getter = {
        ("HTMLFrameElement", "contentDocument"): "ConstGetterVal::Null",
        ("HTMLFrameElement", "contentWindow"): "ConstGetterVal::Null",
        ("HTMLObjectElement", "contentDocument"): "ConstGetterVal::Null",
        ("HTMLObjectElement", "contentWindow"): "ConstGetterVal::Null",
        ("HTMLFieldSetElement", "type"): 'ConstGetterVal::Str("fieldset")',
        ("HTMLOutputElement", "type"): 'ConstGetterVal::Str("output")',
        ("HTMLTextAreaElement", "type"): 'ConstGetterVal::Str("textarea")',
    }
    impl_getter = {
        ("HTMLLegendElement", "form"), ("HTMLInputElement", "list"),
        ("HTMLInputElement", "webkitEntries"), ("HTMLProgressElement", "position"),
        ("HTMLOptionElement", "index"), ("HTMLTextAreaElement", "textLength"),
        ("HTMLTrackElement", "readyState"), ("HTMLTrackElement", "track"),
        ("HTMLFieldSetElement", "elements"), ("HTMLMapElement", "areas"),
        ("HTMLSelectElement", "type"),
    }
    impl_accessor = (
        {
            ("HTMLScriptElement", "async"), ("HTMLTitleElement", "text"),
            ("HTMLTemplateElement", "shadowRootReferenceTarget"),
            ("HTMLStyleElement", "disabled"), ("HTMLScriptElement", "text"),
            ("HTMLScriptElement", "innerText"), ("HTMLScriptElement", "textContent"),
            ("HTMLBaseElement", "href"), ("HTMLInputElement", "height"),
            ("HTMLInputElement", "width"), ("HTMLButtonElement", "popoverTargetElement"),
            ("HTMLInputElement", "popoverTargetElement"),
            ("HTMLButtonElement", "commandForElement"), ("HTMLMarqueeElement", "loop"),
            ("HTMLOutputElement", "defaultValue"), ("HTMLOutputElement", "value"),
            ("HTMLTextAreaElement", "defaultValue"), ("HTMLSelectElement", "length"),
        }
        | {("HTMLMeterElement", n) for n in ("min", "max", "value", "low", "high", "optimum")}
        | {("HTMLProgressElement", n) for n in ("value", "max")}
    )
    impl_method = {
        ("HTMLEmbedElement", "getSVGDocument"): 0,
        ("HTMLIFrameElement", "getSVGDocument"): 0,
        ("HTMLObjectElement", "getSVGDocument"): 0,
        ("HTMLAnchorElement", "toString"): 0,
        ("HTMLAreaElement", "toString"): 0,
        ("HTMLFormElement", "requestSubmit"): 0,
        ("HTMLFormElement", "submit"): 0,
        ("HTMLInputElement", "showPicker"): 0,
        ("HTMLSelectElement", "showPicker"): 0,
        ("HTMLSelectElement", "item"): 1,
        ("HTMLSelectElement", "namedItem"): 1,
        ("HTMLMarqueeElement", "start"): 0,
        ("HTMLMarqueeElement", "stop"): 0,
        ("HTMLSlotElement", "assign"): 0,
    }
    leave_set = (
        {("HTMLFormElement", n) for n in ("checkValidity", "reportValidity", "reset", "elements", "length")}
        | {("HTMLIFrameElement", n) for n in ("contentDocument", "contentWindow")}
        | {("HTMLLinkElement", "sheet"), ("HTMLStyleElement", "sheet"), ("HTMLAnchorElement", "origin")}
    )
    token_supported = {}
    for tk, res in hr.get("tokens", {}).items():
        if any(isinstance(v, str) and v.startswith("THROW") for v in res.values()):
            token_supported[tk] = None
        else:
            token_supported[tk] = sorted(t for t, v in res.items() if v is True)

    iface_tags = {
        "HTMLAnchorElement": ["a"], "HTMLAreaElement": ["area"],
        "HTMLBaseElement": ["base"], "HTMLBRElement": ["br"],
        "HTMLButtonElement": ["button"], "HTMLDirectoryElement": ["dir"],
        "HTMLDListElement": ["dl"], "HTMLEmbedElement": ["embed"],
        "HTMLFieldSetElement": ["fieldset"], "HTMLFontElement": ["font"],
        "HTMLFormElement": ["form"], "HTMLFrameElement": ["frame"],
        "HTMLHRElement": ["hr"], "HTMLIFrameElement": ["iframe"],
        "HTMLInputElement": ["input"], "HTMLLegendElement": ["legend"],
        "HTMLLinkElement": ["link"], "HTMLMapElement": ["map"],
        "HTMLMarqueeElement": ["marquee"], "HTMLMenuElement": ["menu"],
        "HTMLMetaElement": ["meta"], "HTMLModElement": ["ins", "del"],
        "HTMLObjectElement": ["object"], "HTMLOptGroupElement": ["optgroup"],
        "HTMLOptionElement": ["option"], "HTMLOutputElement": ["output"],
        "HTMLParamElement": ["param"], "HTMLPreElement": ["pre"],
        "HTMLQuoteElement": ["blockquote", "q"], "HTMLScriptElement": ["script"],
        "HTMLSelectElement": ["select"], "HTMLSlotElement": ["slot"],
        "HTMLSourceElement": ["source"], "HTMLStyleElement": ["style"],
        "HTMLTableCaptionElement": ["caption"], "HTMLTemplateElement": ["template"],
        "HTMLTextAreaElement": ["textarea"], "HTMLTimeElement": ["time"],
        "HTMLTrackElement": ["track"],
    }
    kinds_map = {
        "string": "String", "string-nte": "StringNte",
        "boolean-presence": "BoolPresence", "boolean-truefalse": "BoolTrueFalse",
        "enum": "Enum", "string-known": "Enum", "known-fallback": "Enum",
        "unsigned-long": "UnsignedLong", "unsigned-long-dim": "UnsignedLongDim",
        "ulong-def": "UlongDef", "long": "Long",
        "crossorigin": "Crossorigin", "url": "Url",
    }

    spec_lines: list[str] = []
    plan_lines: list[str] = []

    def sstr(v):
        return v if isinstance(v, str) else ""

    for iface in scope_ifaces:
        short = iface[4:-7]
        order = hr["order"][iface]
        kinds = hr["kinds"][iface]
        fps = hr["fp"][iface]
        entries: list[str] = []
        for m in order:
            if m == "constructor":
                continue
            key = (iface, m)
            k = kinds[m]
            if key in staged or key in leave_set:
                continue
            is_force = "true" if key in force_set else "false"
            if key in const_getter:
                entries.append(
                    f"ReflectEntry::ConstGetter {{ member: {rust_str(m)}, val: {const_getter[key]}, force: {is_force} }}"
                )
                continue
            if key in impl_getter:
                entries.append(
                    f"ReflectEntry::ImplGetter {{ member: {rust_str(m)}, key: {rust_str(short + '.' + m)}, force: {is_force} }}"
                )
                continue
            if key in impl_accessor:
                w = "WrapConv::None" if m in ("textContent", "innerText") else "WrapConv::Str"
                wo = "true" if m == "text" else "false"
                entries.append(
                    f"ReflectEntry::ImplAccessor {{ member: {rust_str(m)}, key: {rust_str(short + '.' + m)}, force: {is_force}, wrap: {w}, wrap_own: {wo} }}"
                )
                continue
            if k == "function":
                if key in impl_method:
                    ln = impl_method[key]
                    entries.append(
                        f"ReflectEntry::ImplMethod {{ member: {rust_str(m)}, key: {rust_str(short + '.' + m)}, arity: {ln} }}"
                    )
                else:
                    ln = int(hr["fnlen"][iface].get(m, 0))
                    entries.append(
                        f"ReflectEntry::DelegateFn {{ member: {rust_str(m)}, arity: {ln} }}"
                    )
                continue
            if k == "number" and key in constants:
                entries.append(
                    f"ReflectEntry::Constant {{ member: {rust_str(m)}, val: {constants[key]} }}"
                )
                continue
            if k not in ("rw", "ro"):
                continue
            if key in delegate_only:
                w = "WrapConv::Str" if m == "text" else "WrapConv::None"
                wo = "true" if m == "text" else "false"
                entries.append(
                    f"ReflectEntry::Delegate {{ member: {rust_str(m)}, wrap: {w}, wrap_own: {wo} }}"
                )
                continue
            if k == "ro":
                entries.append(
                    f"ReflectEntry::Delegate {{ member: {rust_str(m)}, wrap: WrapConv::None, wrap_own: false }}"
                )
                continue
            spec, _why = RC.classify(fps.get(m), k)
            if spec is None:
                entries.append(
                    f"ReflectEntry::Delegate {{ member: {rust_str(m)}, wrap: WrapConv::None, wrap_own: false }}"
                )
                continue
            if spec["kind"] == "tokenlist":
                sup = token_supported.get(f"{iface}.{m}")
                if sup is None:
                    sup_expr = "None"
                else:
                    sup_expr = "Some(&[" + ", ".join(rust_str(t) for t in sup) + "])"
                entries.append(
                    f"ReflectEntry::TokenList {{ member: {rust_str(m)}, attr: {rust_str(spec['attr'])}, supported: {sup_expr} }}"
                )
                continue

            # Measured ReflectSpec
            spec_idx = len(spec_lines)
            sk = spec["kind"]
            enum_map = dict(spec.get("map") or {})
            if iface == "HTMLLinkElement" and m == "as":
                for dest in (
                    "audio", "audioworklet", "document", "embed", "fetch", "font",
                    "frame", "iframe", "image", "json", "manifest", "object",
                    "paintworklet", "report", "script", "serviceworker",
                    "sharedworker", "style", "track", "video", "webidentity",
                    "worker", "xslt",
                ):
                    enum_map[dest] = dest
            if sk in ("string-known", "known-fallback") and not enum_map:
                enum_map = {x: x for x in spec.get("known", [])}
            if sk in ("enum", "string-known", "known-fallback"):
                invalid = sstr(spec.get("invalid", spec.get("fallback", spec.get("default", ""))))
                missing = sstr(spec.get("missing", spec.get("default", "")))
            elif sk in ("string", "string-nte"):
                invalid = ""
                missing = sstr(spec.get("default", ""))
            else:
                invalid = ""
                missing = ""
            udefault = spec.get("default", 0) if sk == "ulong-def" else 0
            map_entries = ", ".join(
                f"({rust_str(mk)}, {rust_str(mv)})" for mk, mv in sorted(enum_map.items())
            )
            empty = f"Some({rust_str(spec['empty'])})" if "empty" in spec else "None"
            dflt_str = missing if sk in ("enum", "string-known", "known-fallback") else str(spec.get("default", ""))
            tags = ", ".join(rust_str(t) for t in iface_tags[iface])
            spec_lines.append(
                f"    ReflectSpec {{ iface: {rust_str(iface)}, member: {rust_str(m)}, "
                f"attr: {rust_str(spec['attr'])}, kind: ReflectKind::{kinds_map[sk]}, "
                f"default: {rust_str(dflt_str)}, invalid: {rust_str(invalid)}, empty: {empty}, "
                f"map: &[{map_entries}], min: {spec.get('min', 0)}, udefault: {udefault}, "
                f"fallback_doc: {'true' if spec.get('fallbackDoc') else 'false'}, "
                f"null_removes: {'true' if spec.get('nullRemoves') else 'false'}, tags: &[{tags}] }},"
            )
            wrap_expr = {
                "string": "WrapConv::Str",
                "url": "WrapConv::Str",
                "enum": "WrapConv::Str",
                "string-nte": "WrapConv::Nte",
            }.get(sk, "WrapConv::None")
            entries.append(
                f"ReflectEntry::Reflect {{ member: {rust_str(m)}, spec_idx: {spec_idx}, force: {is_force}, wrap: {wrap_expr} }}"
            )

        clean_order = ", ".join(rust_str(n) for n in order if (iface, n) not in staged)
        entries_body = ",\n        ".join(entries)
        plan_lines.append(
            f"    ReflectIfacePlan {{\n"
            f"        iface: {rust_str(iface)},\n"
            f"        entries: &[\n        {entries_body}\n        ],\n"
            f"        order: &[{clean_order}],\n"
            f"    }},"
        )

    # HTMLDataElement.value string reflection (not in the 145 htmlreflect-truth scope)
    data_val_idx = len(spec_lines)
    spec_lines.append(
        '    ReflectSpec { iface: "HTMLDataElement", member: "value", '
        'attr: "value", kind: ReflectKind::String, '
        'default: "", invalid: "", empty: None, '
        'map: &[], min: 0, udefault: 0, '
        'fallback_doc: false, null_removes: false, tags: &["data"] },'
    )
    plan_lines.append(
        '    ReflectIfacePlan {\n'
        '        iface: "HTMLDataElement",\n'
        '        entries: &[\n'
        f'        ReflectEntry::Reflect {{ member: "value", spec_idx: {data_val_idx}, force: true, wrap: WrapConv::Str }}\n'
        '        ],\n'
        '        order: &["constructor", "value"],\n'
        '    },'
    )

    out = [
        "// GENERATED by `tools/webplatform/gen/gen_webidl_rust.py --reflect` directly from",
        "// `tools/webplatform/chrome/htmlreflect-truth-157.json` + `reflect_classify.py` — DO NOT EDIT.",
        "",
        "#[allow(unused_imports)]",
        "use diting_runtime::webidl::{",
        "    ConstGetterVal, ReflectEntry, ReflectIfacePlan, ReflectKind, ReflectSpec, WrapConv,",
        "};",
        "",
        "#[rustfmt::skip]",
        "pub static SPECS: &[ReflectSpec] = &[",
        *spec_lines,
        "];",
        "",
        "#[allow(dead_code)]",
        "#[rustfmt::skip]",
        "pub static PLAN: &[ReflectIfacePlan] = &[",
        *plan_lines,
        "];",
        "",
    ]
    return "\n".join(out), {"reflect_specs": len(spec_lines), "reflect_ifaces": len(plan_lines)}


def generate_extras():
    # 1. Blank canvas Chrome-exact readout data URLs (replaces canvas_face.js / gen_canvas_face.py)
    consts = json.load(open(CANVAS_BLANK_CONSTS, encoding="utf-8"))
    canvas_rows = []
    for dim, formats in consts.items():
        for fmt, url in formats.items():
            canvas_rows.append(
                f"    CanvasBlankConst {{ fmt: {rust_str(fmt)}, dims: {rust_str(dim)}, data_url: {rust_str(url)} }},"
            )

    # 2. WebGL extension specifications (replaces webgl_ext.js / gen_webgl_ext.py)
    gl_d = json.load(open(WEBGL_EXT_157, encoding="utf-8"))
    gl_d2 = json.load(open(WEBGL_EXT_157_METAL, encoding="utf-8")) if os.path.exists(WEBGL_EXT_157_METAL) else None
    gl_optional = {
        ("OESVertexArrayObject", "bindVertexArrayOES"),
        ("OESVertexArrayObject", "deleteVertexArrayOES"),
        ("OESVertexArrayObject", "isVertexArrayOES"),
    }
    gl_table = {}
    for src in [gl_d] + ([gl_d2] if gl_d2 else []):
        for key in ("gl1", "gl2"):
            for name, v in src[key].items():
                ent = (v["tag"][len("[object "):-1], v["members"])
                if name in gl_table and gl_table[name] != ent:
                    sys.exit(f"extension {name} differs between capture legs")
                gl_table[name] = ent
    gl_rows = []
    for name in sorted(gl_table):
        tag, members = gl_table[name]
        m_rows = []
        for k, kind, val, _fl in members:
            is_method = kind != "n"
            nreq = 0 if (is_method and (tag, k) in gl_optional) else int(val)
            m_rows.append(
                f"        WebGlExtMember {{ name: {rust_str(k)}, is_method: {'true' if is_method else 'false'}, val: {int(val)}, nreq: {nreq} }},"
            )
        m_body = "\n" + "\n".join(m_rows) + "\n    " if m_rows else ""
        gl_rows.append(
            f"    WebGlExtSpec {{ ext_name: {rust_str(name)}, iface_tag: {rust_str(tag)}, members: &[{m_body}] }},"
        )

    # 3. SVG filter animated reflectors (replaces svg_filters.js / gen_svg_filters.py)
    svg_d = json.load(open(SVG_FILTERS_157, encoding="utf-8"))
    shape_t = json.load(open(SHAPE_157, encoding="utf-8"))
    svg_kw = {
        "SVGFEBlendElement.mode": {"normal": 1, "multiply": 2, "screen": 3, "darken": 4, "lighten": 5, "overlay": 6, "color-dodge": 7, "color-burn": 8, "hard-light": 9, "soft-light": 10, "difference": 11, "exclusion": 12, "hue": 13, "saturation": 14, "color": 15, "luminosity": 16},
        "SVGFEColorMatrixElement.type": {"matrix": 1, "saturate": 2, "hueRotate": 3, "luminanceToAlpha": 4},
        "SVGFECompositeElement.operator": {"over": 1, "in": 2, "out": 3, "atop": 4, "xor": 5, "arithmetic": 6},
        "SVGFEConvolveMatrixElement.edgeMode": {"duplicate": 1, "wrap": 2, "none": 3},
        "SVGFEDisplacementMapElement.xChannelSelector": {"R": 1, "G": 2, "B": 3, "A": 4},
        "SVGFEDisplacementMapElement.yChannelSelector": {"R": 1, "G": 2, "B": 3, "A": 4},
        "SVGFEMorphologyElement.operator": {"erode": 1, "dilate": 2},
        "SVGFETurbulenceElement.type": {"fractalNoise": 1, "turbulence": 2},
        "SVGFETurbulenceElement.stitchTiles": {"stitch": 1, "noStitch": 2},
        "SVGTextPathElement.method": {"align": 1, "stretch": 2},
        "SVGTextPathElement.spacing": {"auto": 1, "exact": 2},
        "SVGMaskElement.maskUnits": {"userSpaceOnUse": 1, "objectBoundingBox": 2},
        "SVGMaskElement.maskContentUnits": {"userSpaceOnUse": 1, "objectBoundingBox": 2},
        "SVGFilterElement.filterUnits": {"userSpaceOnUse": 1, "objectBoundingBox": 2},
        "SVGFilterElement.primitiveUnits": {"userSpaceOnUse": 1, "objectBoundingBox": 2},
        "SVGComponentTransferFunctionElement.type": {"identity": 1, "table": 2, "discrete": 3, "linear": 4, "gamma": 5},
    }
    svg_pairs = {
        "stdDeviationX": ("stdDeviation", 0), "stdDeviationY": ("stdDeviation", 1),
        "kernelUnitLengthX": ("kernelUnitLength", 0), "kernelUnitLengthY": ("kernelUnitLength", 1),
        "baseFrequencyX": ("baseFrequency", 0), "baseFrequencyY": ("baseFrequency", 1),
        "radiusX": ("radius", 0), "radiusY": ("radius", 1),
        "orderX": ("order", 0), "orderY": ("order", 1),
    }
    svg_len_def = {
        "SVGMaskElement": {"x": (-10.0, 2), "y": (-10.0, 2), "width": (120.0, 2), "height": (120.0, 2)},
        "SVGFilterElement": {"x": (-10.0, 2), "y": (-10.0, 2), "width": (120.0, 2), "height": (120.0, 2)},
    }
    svg_rows = []
    svg_member_count = 0
    for iface, mem in svg_d.items():
        if iface.startswith("__"):
            continue
        order = [m for m in shape_t[iface]["order"] if m in mem and "const" not in mem[m]]
        m_rows = []
        for m in order:
            x = mem[m]
            if "c" in x:
                c = x["c"]
                b = x.get("b") or ["val", None]
                attr, pi = svg_pairs.get(m, ("in" if m == "in1" else m, None))
                pi_rs = f"Some({pi})" if pi is not None else "None"
                if c == "SVGAnimatedEnumeration":
                    kw = svg_kw.get(f"{iface}.{m}") or svg_kw.get(f"SVGComponentTransferFunctionElement.{m}", {})
                    kw_rs = ", ".join(f"({rust_str(kk)}, {int(vv)})" for kk, vv in kw.items())
                    mx = max(kw.values()) if kw else 0
                    kind_rs = f"SvgFilterKind::Enum {{ def: {int(b[1])}, max: {mx}, kw: &[{kw_rs}] }}"
                elif c == "SVGAnimatedString":
                    kind_rs = "SvgFilterKind::Str"
                elif c == "SVGAnimatedNumber":
                    kind_rs = f"SvgFilterKind::Num {{ def: {float(b[1])!r}, pair_idx: {pi_rs} }}"
                elif c == "SVGAnimatedInteger":
                    kind_rs = f"SvgFilterKind::Int {{ def: {int(b[1])}, pair_idx: {pi_rs} }}"
                elif c == "SVGAnimatedBoolean":
                    kind_rs = f"SvgFilterKind::Bool {{ def: {'true' if b[1] else 'false'} }}"
                elif c == "SVGAnimatedNumberList":
                    kind_rs = "SvgFilterKind::NumList"
                elif c == "SVGAnimatedPreserveAspectRatio":
                    kind_rs = "SvgFilterKind::Par"
                elif c == "SVGAnimatedRect":
                    kind_rs = "SvgFilterKind::Rect"
                elif c == "SVGStringList":
                    kind_rs = "SvgFilterKind::StrList"
                elif c == "SVGAnimatedLength":
                    kind_rs = f"SvgFilterKind::Len {{ def_val: {float(b[2])!r}, def_unit: {int(b[1])}, pct_flag: false }}"
                else:
                    continue
                m_rows.append(f"        SvgFilterMember {{ name: {rust_str(m)}, attr: {rust_str(attr)}, kind: {kind_rs} }},")
            elif "err" in x and m in ("x", "y", "width", "height"):
                dv, du = svg_len_def.get(iface, {}).get(m, (0.0, 2))
                kind_rs = f"SvgFilterKind::Len {{ def_val: {float(dv)!r}, def_unit: {int(du)}, pct_flag: true }}"
                m_rows.append(f"        SvgFilterMember {{ name: {rust_str(m)}, attr: {rust_str(m)}, kind: {kind_rs} }},")
            elif "t" in x and x["t"] in ("string", "boolean", "number"):
                tp = x["t"]
                if tp == "string":
                    kind_rs = f"SvgFilterKind::PlainStr {{ def: {rust_str(x['v'])} }}"
                elif tp == "boolean":
                    kind_rs = f"SvgFilterKind::PlainBool {{ def: {'true' if x['v'] else 'false'} }}"
                else:
                    kind_rs = f"SvgFilterKind::PlainNum {{ def: {float(x['v'])!r} }}"
                m_rows.append(f"        SvgFilterMember {{ name: {rust_str(m)}, attr: {rust_str(m)}, kind: {kind_rs} }},")
        if m_rows:
            svg_member_count += len(m_rows)
            m_body = "\n" + "\n".join(m_rows) + "\n    "
            svg_rows.append(f"    SvgFilterIfaceSpec {{ iface: {rust_str(iface)}, members: &[{m_body}] }},")

    out = [
        "// GENERATED by `tools/webplatform/gen/gen_webidl_rust.py --extras` directly from",
        "// `xhs-chrome-blank-consts.json`, `webgl-ext-truth-157{,-metal}.json`, and",
        "// `svg-filters-truth-157.json` — DO NOT EDIT.",
        "",
        "#[allow(unused_imports)]",
        "use diting_runtime::webidl::{",
        "    CanvasBlankConst, ExtrasHost, SvgFilterIfaceSpec, SvgFilterKind, SvgFilterMember,",
        "    WebGlExtMember, WebGlExtSpec,",
        "};",
        "",
        "#[rustfmt::skip]",
        "pub static CANVAS_BLANKS: &[CanvasBlankConst] = &[",
        *canvas_rows,
        "];",
        "",
        "#[rustfmt::skip]",
        "pub static WEBGL_EXTS: &[WebGlExtSpec] = &[",
        *gl_rows,
        "];",
        "",
        "#[rustfmt::skip]",
        "pub static SVG_FILTERS: &[SvgFilterIfaceSpec] = &[",
        *svg_rows,
        "];",
        "",
        "#[allow(dead_code)]",
        "pub const EXTRAS_HOST: ExtrasHost = ExtrasHost {",
        "    canvas_blanks: CANVAS_BLANKS,",
        "    webgl_exts: WEBGL_EXTS,",
        "    svg_filters: SVG_FILTERS,",
        "};",
        "",
    ]
    return "\n".join(out), {
        "canvas_blanks": len(canvas_rows),
        "webgl_exts": len(gl_rows),
        "svg_filter_ifaces": len(svg_rows),
        "svg_filter_members": svg_member_count,
    }


def main():
    args = sys.argv[1:]
    mode_override = None
    report = False
    out_path = DEFAULT_OUT
    finalize_only = None
    reflect_only = None
    extras_only = None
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
        elif args[i] == "--reflect":
            if i + 1 < len(args) and not args[i + 1].startswith("--"):
                reflect_only = args[i + 1]
                i += 2
            else:
                reflect_only = DEFAULT_REFLECT_OUT
                i += 1
        elif args[i] == "--extras":
            if i + 1 < len(args) and not args[i + 1].startswith("--"):
                extras_only = args[i + 1]
                i += 2
            else:
                extras_only = DEFAULT_EXTRAS_OUT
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

    if reflect_only is not None:
        rcode, rstats = generate_reflect()
        if reflect_only != "-":
            os.makedirs(os.path.dirname(os.path.abspath(reflect_only)), exist_ok=True)
            with open(reflect_only, "w", encoding="utf-8") as f:
                f.write(rcode)
        if report:
            print(json.dumps(rstats, indent=2))
        return

    if extras_only is not None:
        ecode, estats = generate_extras()
        if extras_only != "-":
            os.makedirs(os.path.dirname(os.path.abspath(extras_only)), exist_ok=True)
            with open(extras_only, "w", encoding="utf-8") as f:
                f.write(ecode)
        if report:
            print(json.dumps(estats, indent=2))
        return

    code, stats = generate(mode_override)
    if out_path != "-":
        os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
        with open(out_path, "w", encoding="utf-8") as f:
            f.write(code)
    # When run with default paths (no explicit out path), regenerate all checked-in Rust tables too.
    if not explicit_out and mode_override is None:
        fcode, fstats = generate_finalize()
        with open(DEFAULT_FINALIZE_OUT, "w", encoding="utf-8") as f:
            f.write(fcode)
        rcode, rstats = generate_reflect()
        with open(DEFAULT_REFLECT_OUT, "w", encoding="utf-8") as f:
            f.write(rcode)
        ecode, estats = generate_extras()
        with open(DEFAULT_EXTRAS_OUT, "w", encoding="utf-8") as f:
            f.write(ecode)
        stats["finalize"] = fstats
        stats["reflect"] = rstats
        stats["extras"] = estats
    if report:
        print(json.dumps(stats, indent=2))


if __name__ == "__main__":
    main()
