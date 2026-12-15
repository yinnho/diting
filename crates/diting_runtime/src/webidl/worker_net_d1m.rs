//! Worker-scoped network & nested-worker constructor wrappers (`fetch`,
//! `Request`, `XMLHttpRequest`, `Worker`) so relative URLs resolve against
//! the worker's own post-redirect `self.location.href` and nested child
//! workers terminate when their parent closes or is terminated.

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::worker_d1m::call_method;
use v8::Local;

fn cb_tag_worker_internal(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    let kind = args.get(0).int32_value(scope).unwrap_or(-1);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(1)) else {
        return;
    };
    let arg = args.get(2);
    match kind {
        0 => {
            super::v8_util::set_priv_bool(
                scope,
                target,
                super::v8_util::PRIV_FETCH_SKIP_DOC_CSP,
                true,
            );
            if arg.is_string() && arg.boolean_value(scope) {
                super::v8_util::set_priv_val(
                    scope,
                    target,
                    super::v8_util::PRIV_FETCH_WORKER_WID,
                    arg,
                );
            }
        }
        1 => {
            super::v8_util::set_priv_bool(
                scope,
                target,
                super::v8_util::PRIV_FETCH_WORKER_OPAQUE,
                true,
            );
        }
        2 => {
            super::v8_util::set_priv_bool(scope, target, super::v8_util::PRIV_XHR_IS_WORKER, true);
            if arg.is_string() && arg.boolean_value(scope) {
                super::v8_util::set_priv_val(
                    scope,
                    target,
                    super::v8_util::PRIV_XHR_WORKER_WID,
                    arg,
                );
            }
        }
        3 => {
            super::v8_util::set_priv_bool(scope, target, super::v8_util::PRIV_WS_WORKER_FLAG, true);
        }
        _ => {}
    }
}

pub(super) fn attach_worker_network_wrappers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    surf: Local<'_, v8::Object>,
    wid: &str,
    owner: Option<Local<'_, v8::Object>>,
) {
    const PRIV_FACTORY: &str = "diting:attach_worker_net_factory";
    let factory = match super::v8_util::get_priv_val(scope, global, PRIV_FACTORY)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        Some(f) => f,
        None => {
            let Some(fc) = get_prop(scope, global, "Function")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let src = r#"
                const origFetch = surf.fetch || globalThis.fetch;
                const OrigRequest = surf.Request || globalThis.Request;
                const OrigXHR = surf.XMLHttpRequest || globalThis.XMLHttpRequest;
                const OrigWS = surf.WebSocket || globalThis.WebSocket;
                const OrigWorker = surf.Worker || globalThis.Worker;
                const OrigMC = surf.MessageChannel || globalThis.MessageChannel;
                const HeadersCtor = surf.Headers || globalThis.Headers;
                const URLCtor = surf.URL || globalThis.URL;
                const workerBase = () => String((surf.location && surf.location.href) || '');
                const resolveAgainstWorker = (raw) => {
                    if (typeof URLCtor !== 'function') return String(raw);
                    const wb = workerBase();
                    const s = String(raw);
                    if (!wb) return s;
                    try {
                        return new URLCtor(s, wb).href;
                    } catch (_) {
                        return s;
                    }
                };
                if (typeof OrigRequest === 'function' && typeof URLCtor === 'function') {
                    const WorkerRequest = ({ Request: function(input, init) {
                        if (!new.target) return OrigRequest.apply(this, arguments);
                        let target = input;
                        if (arguments.length >= 1 && !(input instanceof OrigRequest)) {
                            const wb = workerBase();
                            if (wb) target = new URLCtor(String(input), wb).href;
                        }
                        const args = arguments.length >= 2 ? [target, init] : (arguments.length >= 1 ? [target] : []);
                        return Reflect.construct(OrigRequest, args, new.target);
                    }}).Request;
                    Object.defineProperty(WorkerRequest, 'prototype', { value: OrigRequest.prototype, writable: false, enumerable: false, configurable: false });
                    try { Object.setPrototypeOf(WorkerRequest, OrigRequest); } catch (_) {}
                    surf.Request = WorkerRequest;
                }
                if (typeof origFetch === 'function') {
                    surf.fetch = function fetch(input, init) {
                        if (arguments.length < 1) {
                            return origFetch.apply(globalThis, arguments);
                        }
                        let target = input;
                        const isReq = typeof OrigRequest === 'function' && (input instanceof OrigRequest);
                        if (!isReq && typeof URLCtor === 'function') {
                            const wb = workerBase();
                            if (wb) {
                                try {
                                    target = new URLCtor(String(input), wb).href;
                                } catch (err) {
                                    return Promise.reject(err);
                                }
                            }
                        }
                        const next = init ? Object.assign({}, init) : {};
                        tagInternal(0, next, wid);
                        const targetUrlStr = isReq ? String(input.url || '') : String(target || '');
                        if (typeof surf.__diting_checkWorkerCsp === 'function' && targetUrlStr) {
                            if (!surf.__diting_checkWorkerCsp('connect', targetUrlStr)) {
                                return Promise.reject(new TypeError('Failed to fetch: Refused to connect because it violates Content Security Policy'));
                            }
                        }
                        const wbNow = workerBase();
                        const isOpaqueDataOrigin = !!(wbNow && /^data:/i.test(String(wbNow)));
                        if (isOpaqueDataOrigin) {
                            tagInternal(1, next);
                        }
                        if (wid) {
                            let baseH = (init && init.headers) || (target && typeof target === 'object' && target.headers) || undefined;
                            if (typeof HeadersCtor === 'function') {
                                const h = new HeadersCtor(baseH);
                                h.set('__diting_worker_wid', wid);
                                next.headers = h;
                            } else {
                                const h = Object.assign({}, baseH || {});
                                h['__diting_worker_wid'] = wid;
                                next.headers = h;
                            }
                        }
                        return origFetch.call(globalThis, target, next);
                    };
                }
                if (typeof OrigXHR === 'function') {
                    const OrigXHRET = surf.XMLHttpRequestEventTarget || globalThis.XMLHttpRequestEventTarget;
                    const workerXHRProto = Object.create((OrigXHRET && OrigXHRET.prototype) || Object.prototype);
                    if (OrigXHR.prototype) {
                        for (const key of Reflect.ownKeys(OrigXHR.prototype)) {
                            if (key === 'responseXML' || key === 'constructor') continue;
                            const desc = Object.getOwnPropertyDescriptor(OrigXHR.prototype, key);
                            if (desc) {
                                try {
                                    Object.defineProperty(workerXHRProto, key, Object.assign({}, desc, { configurable: true }));
                                } catch (_) {}
                            }
                        }
                    }
                    const origOpen = OrigXHR.prototype && OrigXHR.prototype.open;
                    const origSend = OrigXHR.prototype && OrigXHR.prototype.send;
                    const origRtDesc = OrigXHR.prototype && Object.getOwnPropertyDescriptor(OrigXHR.prototype, 'responseText');
                    const origTypeDesc = OrigXHR.prototype && Object.getOwnPropertyDescriptor(OrigXHR.prototype, 'responseType');
                    if (typeof origOpen === 'function') {
                        try {
                            Object.defineProperty(workerXHRProto, 'open', {
                                configurable: true,
                                writable: true,
                                enumerable: true,
                                value: function open(method, url) {
                                    const args = Array.prototype.slice.call(arguments);
                                    if (args.length >= 2) {
                                        args[1] = resolveAgainstWorker(args[1]);
                                        this.__diting_xhrUrl = args[1];
                                        this.__diting_xhrAsync = args.length < 3 ? true : Boolean(args[2]);
                                    }
                                    return origOpen.apply(this, args);
                                },
                            });
                        } catch (_) {}
                    }
                    if (typeof origSend === 'function') {
                        try {
                            Object.defineProperty(workerXHRProto, 'send', {
                                configurable: true,
                                writable: true,
                                enumerable: true,
                                value: function send(body) {
                                    const u = this.__diting_xhrUrl;
                                    if (u && typeof surf.__diting_checkWorkerCsp === 'function') {
                                        if (!surf.__diting_checkWorkerCsp('connect', u)) {
                                            if (this.__diting_xhrAsync === false) {
                                                throw new DOMException('Failed to execute \'send\' on \'XMLHttpRequest\': Refused to connect because it violates Content Security Policy', 'NetworkError');
                                            }
                                            const selfXhr = this;
                                            setTimeout(function () {
                                                try {
                                                    selfXhr.dispatchEvent(new Event('error'));
                                                    selfXhr.dispatchEvent(new Event('loadend'));
                                                } catch (_) {}
                                            }, 0);
                                            return;
                                        }
                                    }
                                    return origSend.apply(this, arguments);
                                },
                            });
                        } catch (_) {}
                    }
                    if (origRtDesc && typeof origRtDesc.get === 'function') {
                        try {
                            Object.defineProperty(workerXHRProto, 'responseText', {
                                configurable: true,
                                enumerable: true,
                                get: function responseText() {
                                    const rt = this.responseType;
                                    if (rt !== '' && rt !== 'text') {
                                        throw new DOMException(
                                            "Failed to read the 'responseText' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'text'.",
                                            'InvalidStateError',
                                        );
                                    }
                                    return origRtDesc.get.call(this);
                                },
                            });
                        } catch (_) {}
                    }
                    if (origTypeDesc && typeof origTypeDesc.get === 'function' && typeof origTypeDesc.set === 'function') {
                        try {
                            Object.defineProperty(workerXHRProto, 'responseType', {
                                configurable: true,
                                enumerable: true,
                                get: function responseType() {
                                    return origTypeDesc.get.call(this);
                                },
                                set: function responseType(val) {
                                    if (String(val) === 'document') return;
                                    origTypeDesc.set.call(this, val);
                                },
                            });
                        } catch (_) {}
                    }
                    const WorkerXMLHttpRequest = ({ XMLHttpRequest: function() {
                        if (!new.target) return OrigXHR.apply(this, arguments);
                        const xhr = Reflect.construct(OrigXHR, arguments, new.target);
                        tagInternal(2, xhr, wid);
                        if (wid) {
                            try {
                                Object.defineProperty(xhr, '__diting_worker_wid', { value: wid, configurable: true });
                            } catch (_) {
                                xhr.__diting_worker_wid = wid;
                            }
                        }
                        return xhr;
                    }}).XMLHttpRequest;
                    try {
                        Object.defineProperty(workerXHRProto, 'constructor', {
                            value: WorkerXMLHttpRequest,
                            writable: true,
                            enumerable: false,
                            configurable: true,
                        });
                    } catch (_) {}
                    Object.defineProperty(WorkerXMLHttpRequest, 'prototype', { value: workerXHRProto, writable: false, enumerable: false, configurable: false });
                    try { Object.setPrototypeOf(WorkerXMLHttpRequest, OrigXHR); } catch (_) {}
                    surf.XMLHttpRequest = WorkerXMLHttpRequest;
                }
                if (typeof OrigWS === 'function') {
                    const WorkerWebSocket = ({ WebSocket: function(url, protocols) {
                        if (!new.target) return OrigWS.apply(this, arguments);
                        const args = Array.prototype.slice.call(arguments);
                        if (args.length >= 1) {
                            let resolved = resolveAgainstWorker(args[0]);
                            if (typeof resolved === 'string') {
                                if (/^http:/i.test(resolved)) resolved = 'ws:' + resolved.slice(5);
                                else if (/^https:/i.test(resolved)) resolved = 'wss:' + resolved.slice(6);
                            }
                            args[0] = resolved;
                            if (typeof surf.__diting_checkWorkerCsp === 'function') {
                                if (!surf.__diting_checkWorkerCsp('connect', resolved)) {
                                    throw new DOMException("Refused to connect to '" + resolved + "' because it violates Content Security Policy.", 'SecurityError');
                                }
                            }
                        }
                        const ws = Reflect.construct(OrigWS, args, new.target);
                        tagInternal(3, ws);
                        return ws;
                    }}).WebSocket;
                    Object.defineProperty(WorkerWebSocket, 'prototype', { value: OrigWS.prototype, writable: false, enumerable: false, configurable: false });
                    for (const c of ['CONNECTING', 'OPEN', 'CLOSING', 'CLOSED']) {
                        if (c in OrigWS) {
                            try { Object.defineProperty(WorkerWebSocket, c, { value: OrigWS[c], enumerable: true }); } catch (_) {}
                        }
                    }
                    try { Object.setPrototypeOf(WorkerWebSocket, OrigWS); } catch (_) {}
                    surf.WebSocket = WorkerWebSocket;
                }
                if (typeof OrigWorker === 'function') {
                    const WorkerNested = ({ Worker: function(url, options) {
                        if (!new.target) return OrigWorker.apply(this, arguments);
                        const args = Array.prototype.slice.call(arguments);
                        if (args.length >= 1) {
                            const isTtUrl = typeof globalThis.trustedTypes === 'object'
                                && globalThis.trustedTypes
                                && typeof globalThis.trustedTypes.isScriptURL === 'function'
                                && globalThis.trustedTypes.isScriptURL(args[0]);
                            const ttActive = globalThis._OPS
                                && typeof globalThis._OPS.op_csp_tt_sink_required === 'function'
                                && globalThis._OPS.op_csp_tt_sink_required() !== 0;
                            if (!isTtUrl && !ttActive) {
                                const wb = workerBase();
                                const raw = String(args[0]);
                                if (wb && typeof URLCtor === 'function') {
                                    try {
                                        args[0] = new URLCtor(raw, wb).href;
                                    } catch (_) {
                                        args[0] = raw;
                                    }
                                }
                            }
                        }
                        const child = Reflect.construct(OrigWorker, args, new.target);
                        if (owner && typeof owner === 'object') {
                            if (!Array.isArray(owner._childWorkers)) {
                                owner._childWorkers = [];
                            }
                            owner._childWorkers.push(child);
                            if (owner._terminated || owner._closed) {
                                try { child.terminate(); } catch (_) {}
                            }
                        }
                        return child;
                    }}).Worker;
                    Object.defineProperty(WorkerNested, 'prototype', { value: OrigWorker.prototype, writable: false, enumerable: false, configurable: false });
                    try { Object.setPrototypeOf(WorkerNested, OrigWorker); } catch (_) {}
                    surf.Worker = WorkerNested;
                }
                if (typeof OrigMC === 'function' && owner && typeof owner === 'object') {
                    const WorkerMC = ({ MessageChannel: function() {
                        const mc = Reflect.construct(OrigMC, arguments, new.target || OrigMC);
                        if (!Array.isArray(owner._ownedPorts)) owner._ownedPorts = [];
                        if (mc && mc.port1) owner._ownedPorts.push(mc.port1);
                        if (mc && mc.port2) owner._ownedPorts.push(mc.port2);
                        return mc;
                    }}).MessageChannel;
                    Object.defineProperty(WorkerMC, 'prototype', { value: OrigMC.prototype, writable: false, enumerable: false, configurable: false });
                    try { Object.setPrototypeOf(WorkerMC, OrigMC); } catch (_) {}
                    surf.MessageChannel = WorkerMC;
                }
            "#;
            let params: [Local<v8::Value>; 5] = [
                v8_str(scope, "surf").into(),
                v8_str(scope, "wid").into(),
                v8_str(scope, "owner").into(),
                v8_str(scope, "tagInternal").into(),
                v8_str(scope, src).into(),
            ];
            let Some(f) = crate::vm::with_internal_codegen_allowed(scope, |s| {
                fc.new_instance(s, &params)
                    .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())
            }) else {
                return;
            };
            super::v8_util::set_priv_val(scope, global, PRIV_FACTORY, f.into());
            f
        }
    };
    let Some(tag_fn) = v8::Function::new(scope, cb_tag_worker_internal) else {
        return;
    };
    let wv = v8_str(scope, wid);
    let ov: Local<v8::Value> = owner
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    let _ = factory.call(
        scope,
        global.into(),
        &[surf.into(), wv.into(), ov, tag_fn.into()],
    );
}

/// Recursively terminates any nested child workers owned by `owner`.
pub(super) fn terminate_child_workers(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
) {
    let Some(children) =
        get_prop(scope, owner, "_childWorkers").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let empty = v8::Array::new(scope, 0);
    set_prop(scope, owner, "_childWorkers", empty.into());
    for i in 0..children.length() {
        if let Some(child) = children
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, child, "terminate", &[]);
        }
    }
}

/// Installs worker-only / worker-scoped extra surface APIs:
/// - `FileReaderSync` (Worker-only interface)
/// - `requestAnimationFrame` / `cancelAnimationFrame` (DedicatedWorkerGlobalScope)
/// - Opaque-origin `indexedDB` SecurityError guard (`data:` workers)
pub(super) fn attach_worker_extra_surface(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    surf: Local<'_, v8::Object>,
    kind: &str,
    resolved_origin: &str,
) {
    let factory = match get_prop(scope, global, "__diting_attachWorkerExtraSurface")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        Some(f) => f,
        None => {
            let Some(fc) = get_prop(scope, global, "Function")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let src = r#"
                if (!globalThis.__diting_FileReaderSync) {
                    const BlobCtor = globalThis.Blob;
                    const TD = globalThis.TextDecoder;
                    const btoaFn = globalThis.btoa;
                    const readBytes = (blob) => {
                        if (!blob || (typeof BlobCtor === 'function' && !(blob instanceof BlobCtor))) {
                            throw new TypeError("Failed to execute on 'FileReaderSync': parameter 1 is not of type 'Blob'.");
                        }
                        if (blob._bytes instanceof Uint8Array) return blob._bytes;
                        return new Uint8Array(0);
                    };
                    class FileReaderSync {
                        readAsArrayBuffer(blob) {
                            const b = readBytes(blob);
                            return b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength);
                        }
                        readAsBinaryString(blob) {
                            const b = readBytes(blob);
                            let out = '';
                            for (let i = 0; i < b.length; i++) out += String.fromCharCode(b[i]);
                            return out;
                        }
                        readAsText(blob, encoding) {
                            const b = readBytes(blob);
                            const label = encoding === undefined ? 'utf-8' : String(encoding);
                            if (typeof TD === 'function') return new TD(label).decode(b);
                            return this.readAsBinaryString(blob);
                        }
                        readAsDataURL(blob) {
                            const b = readBytes(blob);
                            const mime = (blob && typeof blob.type === 'string' && blob.type) ? blob.type : 'application/octet-stream';
                            let bin = '';
                            for (let i = 0; i < b.length; i++) bin += String.fromCharCode(b[i]);
                            const enc = typeof btoaFn === 'function' ? btoaFn(bin) : '';
                            return 'data:' + mime + ';base64,' + enc;
                        }
                    }
                    Object.defineProperty(FileReaderSync.prototype, Symbol.toStringTag, {
                        value: 'FileReaderSync',
                        configurable: true,
                    });
                    Object.defineProperty(globalThis, '__diting_FileReaderSync', {
                        value: FileReaderSync,
                        configurable: true,
                    });
                }
                surf.FileReaderSync = globalThis.__diting_FileReaderSync;

                if (kind === 'dedicated') {
                    let rafSeq = 0;
                    let lastTs = 0;
                    const rafMap = new Map();
                    surf.requestAnimationFrame = function requestAnimationFrame(cb) {
                        if (typeof cb !== 'function') {
                            throw new TypeError("Failed to execute 'requestAnimationFrame' on 'DedicatedWorkerGlobalScope': parameter 1 is not of type 'Function'.");
                        }
                        const id = ++rafSeq;
                        const st = surf.setTimeout || globalThis.setTimeout;
                        const tid = st.call(surf, function () {
                            rafMap.delete(id);
                            let now = (surf.performance && typeof surf.performance.now === 'function')
                                ? surf.performance.now()
                                : Date.now();
                            if (!(now > lastTs)) now = lastTs + 16;
                            lastTs = now;
                            cb.call(surf, now);
                        }, 16);
                        rafMap.set(id, tid);
                        return id;
                    };
                    surf.cancelAnimationFrame = function cancelAnimationFrame(id) {
                        const tid = rafMap.get(id);
                        if (tid !== undefined) {
                            rafMap.delete(id);
                            const ct = surf.clearTimeout || globalThis.clearTimeout;
                            if (typeof ct === 'function') ct.call(surf, tid);
                        }
                    };
                }

                if (resolvedOrigin === 'null') {
                    const origIdb = surf.indexedDB || globalThis.indexedDB;
                    const IDBFactoryCtor = globalThis.IDBFactory;
                    const opaqueIdb = Object.create(
                        (IDBFactoryCtor && IDBFactoryCtor.prototype) || Object.prototype
                    );
                    const deny = (method) => {
                        throw new DOMException(
                            "Failed to execute '" + method + "' on 'IDBFactory': Access to the Indexed Database API is denied in this context.",
                            'SecurityError',
                        );
                    };
                    opaqueIdb.open = function open() { deny('open'); };
                    opaqueIdb.deleteDatabase = function deleteDatabase() { deny('deleteDatabase'); };
                    opaqueIdb.databases = function databases() {
                        return Promise.reject(new DOMException(
                            "Failed to execute 'databases' on 'IDBFactory': Access to the Indexed Database API is denied in this context.",
                            'SecurityError',
                        ));
                    };
                    if (origIdb && typeof origIdb.cmp === 'function') {
                        opaqueIdb.cmp = origIdb.cmp.bind(origIdb);
                    }
                    try {
                        Object.defineProperty(surf, 'indexedDB', {
                            value: opaqueIdb,
                            configurable: true,
                            enumerable: true,
                            writable: true,
                        });
                    } catch (_) {
                        surf.indexedDB = opaqueIdb;
                    }
                }
            "#;
            let params: [Local<v8::Value>; 4] = [
                v8_str(scope, "surf").into(),
                v8_str(scope, "kind").into(),
                v8_str(scope, "resolvedOrigin").into(),
                v8_str(scope, src).into(),
            ];
            let Some(f) = crate::vm::with_internal_codegen_allowed(scope, |s| {
                fc.new_instance(s, &params)
                    .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())
            }) else {
                return;
            };
            install_hidden_val(scope, global, "__diting_attachWorkerExtraSurface", f.into());
            f
        }
    };
    let kv = v8_str(scope, kind);
    let ov = v8_str(scope, resolved_origin);
    let _ = factory.call(scope, global.into(), &[surf.into(), kv.into(), ov.into()]);
}

pub(super) fn record_worker_owned_ports(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
    ports: Local<'_, v8::Array>,
) {
    if ports.length() == 0 {
        return;
    }
    let list = get_prop(scope, owner, "_ownedPorts")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| {
            let a = v8::Array::new(scope, 0);
            set_prop(scope, owner, "_ownedPorts", a.into());
            a
        });
    for i in 0..ports.length() {
        if let Some(p) = ports.get_index(scope, i) {
            let len = list.length();
            list.set_index(scope, len, p);
        }
    }
}

pub(super) fn close_worker_owned_ports(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) {
    let Some(list) =
        get_prop(scope, owner, "_ownedPorts").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let empty = v8::Array::new(scope, 0);
    set_prop(scope, owner, "_ownedPorts", empty.into());
    for i in 0..list.length() {
        if let Some(p) = list
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if !super::message_port_d1k::is_port_neutered(scope, global, p) {
                super::message_port_d1k::close_port_internal(scope, global, p);
            }
        }
    }
}

/// Clones a WebIDL `ImageData` per HTML StructuredSerialize.
pub(super) fn try_clone_imagedata<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'s, v8::Object>,
    value: Local<'s, v8::Value>,
    seen: Local<'_, v8::Map>,
) -> Option<Local<'s, v8::Value>> {
    let id_ctor = super::clone_helpers_d1h::sc_intrinsic_fn(scope, global, "ImageData")?;
    if !value.instance_of(scope, id_ctor.into()).unwrap_or(false) {
        return None;
    }
    let data_v = get_prop(scope, obj, "data")?;
    let w_v = get_prop(scope, obj, "width")?;
    let h_v = get_prop(scope, obj, "height")?;
    let u8c_ctor = super::clone_helpers_d1h::sc_intrinsic_fn(scope, global, "Uint8ClampedArray")?;
    let data_copy = u8c_ctor.new_instance(scope, &[data_v])?;
    let copy = id_ctor.new_instance(scope, &[data_copy.into(), w_v, h_v])?;
    let _ = seen.set(scope, value, copy.into());
    Some(copy.into())
}

/// Returns true if `obj` is a non-serializable WebIDL platform object
/// (`FormData`, `WorkerNavigator`, `WorkerLocation`, `Navigator`, `Location`,
/// `Worker`, `SharedWorker`, `XMLHttpRequest`, `MessageChannel`, `EventTarget`, etc.).
pub(crate) fn is_uncloneable_platform_obj(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    value: Local<'_, v8::Value>,
) -> bool {
    for ctor_name in [
        "FormData",
        "Navigator",
        "Location",
        "Worker",
        "SharedWorker",
        "XMLHttpRequest",
        "MessageChannel",
        "AbortController",
        "AbortSignal",
        "Event",
        "EventTarget",
        "PerformanceEntry",
        "PerformanceObserver",
        "PerformanceObserverEntryList",
    ] {
        if let Some(c) = super::clone_helpers_d1h::sc_intrinsic_obj(scope, global, ctor_name) {
            if value.instance_of(scope, c).unwrap_or(false) {
                return true;
            }
        }
    }
    let sym_tag = v8::Symbol::get_to_string_tag(scope);
    if let Some(tag_v) = obj.get(scope, sym_tag.into()).filter(|v| v.is_string()) {
        let tag = tag_v.to_rust_string_lossy(scope);
        if matches!(
            tag.as_str(),
            "WorkerNavigator"
                | "WorkerLocation"
                | "WorkerGlobalScope"
                | "DedicatedWorkerGlobalScope"
                | "SharedWorkerGlobalScope"
                | "ServiceWorkerGlobalScope"
                | "FormData"
                | "Navigator"
                | "Location"
                | "NavigatorUAData"
                | "Headers"
                | "Request"
                | "Response"
                | "URL"
                | "URLSearchParams"
                | "Performance"
                | "Crypto"
                | "SubtleCrypto"
                | "ReadableStream"
                | "WritableStream"
                | "TransformStream"
        ) {
            return true;
        }
    }
    false
}
