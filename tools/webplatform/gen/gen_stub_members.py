#!/usr/bin/env python3
"""Generate crates/diting_js/js/stub_members.js: Chrome-shaped members for PURE-STUB interfaces.

  gen_stub_members.py <engine.json> [out.js]
  gen_stub_members.py --refresh-existing [out.js]

A pure stub is an interface whose engine constructor is one of global_surface.js's inert stubs (registered in
__diting_stubs; real classes keep their members as own instance properties, so adding prototype accessors to them
breaks their constructors) and whose prototype carries nothing but `constructor` while Chrome's has members
(USB*, Bluetooth*, XR*, GPU*, most Audio nodes, CSS Typed OM ...). Their prototypes are rebuilt from
the BUILT_FROM shape audit (shape_source.py): accessors (ro/rw), methods (name + length + e/c/w flags), constants (with the
captured value), plus statics. Behaviour contract: on a real instance of the stub (prototype-chain match) a getter returns
undefined, a sync method returns undefined, and a Promise-returning WebIDL method (kind 'p') returns a Promise settling to
a spec-safe default (so feature-detecting sites that chain `.then(...)` do not crash with TypeError on undefined); on any
other receiver they throw `TypeError: Illegal invocation` (Chrome's brand check - fingerprinting scripts call descriptor
getters on {} to detect fakes).
Capture the engine WITHOUT stub_members.js applied (comment it out of build.rs) when regenerating from scratch.
"""
import json, os, re, sys
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, '..'))
from shape_source import built_from_path

# WebIDL operations on stub interfaces that return a Promise.
# Return-shape tags decoded by `pVal(tag)` in the emitted runtime:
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
    ('AudioDecoder', 'flush'): 'u',
    ('AudioDecoder', 'isConfigSupported'): 'c',
    ('AudioEncoder', 'flush'): 'u',
    ('AudioEncoder', 'isConfigSupported'): 'c',
    ('VideoDecoder', 'flush'): 'u',
    ('VideoDecoder', 'isConfigSupported'): 'c',
    ('VideoEncoder', 'flush'): 'u',
    ('VideoEncoder', 'isConfigSupported'): 'c',
    ('ImageDecoder', 'decode'): 'r',
    ('ImageDecoder', 'isTypeSupported'): 'f',
    ('BackgroundFetchManager', 'fetch'): 'r',
    ('BackgroundFetchManager', 'get'): 'u',
    ('BackgroundFetchManager', 'getIds'): 'a',
    ('BackgroundFetchRegistration', 'abort'): 'f',
    ('BackgroundFetchRegistration', 'match'): 'u',
    ('BackgroundFetchRegistration', 'matchAll'): 'a',
    ('BarcodeDetector', 'detect'): 'a',
    ('BarcodeDetector', 'getSupportedFormats'): 'a',
    ('BeforeInstallPromptEvent', 'prompt'): 'r',
    ('Bluetooth', 'getAvailability'): 'f',
    ('Bluetooth', 'requestDevice'): 'r',
    ('BluetoothRemoteGATTServer', 'connect'): 'r',
    ('BluetoothRemoteGATTServer', 'getPrimaryService'): 'r',
    ('BluetoothRemoteGATTServer', 'getPrimaryServices'): 'a',
    ('BluetoothRemoteGATTService', 'getCharacteristic'): 'r',
    ('BluetoothRemoteGATTService', 'getCharacteristics'): 'a',
    ('BluetoothRemoteGATTCharacteristic', 'getDescriptor'): 'r',
    ('BluetoothRemoteGATTCharacteristic', 'getDescriptors'): 'a',
    ('BluetoothRemoteGATTCharacteristic', 'readValue'): 'r',
    ('BluetoothRemoteGATTCharacteristic', 'startNotifications'): 'r',
    ('BluetoothRemoteGATTCharacteristic', 'stopNotifications'): 'r',
    ('BluetoothRemoteGATTCharacteristic', 'writeValue'): 'u',
    ('BluetoothRemoteGATTCharacteristic', 'writeValueWithResponse'): 'u',
    ('BluetoothRemoteGATTCharacteristic', 'writeValueWithoutResponse'): 'u',
    ('BluetoothRemoteGATTDescriptor', 'readValue'): 'r',
    ('BluetoothRemoteGATTDescriptor', 'writeValue'): 'u',
    ('Cache', 'add'): 'u',
    ('Cache', 'addAll'): 'u',
    ('Cache', 'delete'): 'f',
    ('Cache', 'keys'): 'a',
    ('Cache', 'match'): 'u',
    ('Cache', 'matchAll'): 'a',
    ('Cache', 'put'): 'u',
    ('CacheStorage', 'delete'): 'f',
    ('CacheStorage', 'has'): 'f',
    ('CacheStorage', 'keys'): 'a',
    ('CacheStorage', 'match'): 'u',
    ('CacheStorage', 'open'): 'r',
    ('Clipboard', 'read'): 'a',
    ('Clipboard', 'readText'): 'u',
    ('Clipboard', 'write'): 'u',
    ('Clipboard', 'writeText'): 'u',
    ('CookieStore', 'delete'): 'u',
    ('CookieStore', 'get'): 'n',
    ('CookieStore', 'getAll'): 'a',
    ('CookieStore', 'set'): 'u',
    ('CookieStoreManager', 'getSubscriptions'): 'a',
    ('CookieStoreManager', 'subscribe'): 'u',
    ('CookieStoreManager', 'unsubscribe'): 'u',
    ('Credential', 'isConditionalMediationAvailable'): 'f',
    ('CredentialsContainer', 'create'): 'n',
    ('CredentialsContainer', 'get'): 'n',
    ('CredentialsContainer', 'preventSilentAccess'): 'u',
    ('CredentialsContainer', 'store'): 'u',
    ('PublicKeyCredential', 'getClientCapabilities'): 'o',
    ('PublicKeyCredential', 'isConditionalMediationAvailable'): 'f',
    ('PublicKeyCredential', 'isUserVerifyingPlatformAuthenticatorAvailable'): 'f',
    ('PublicKeyCredential', 'signalAllAcceptedCredentials'): 'u',
    ('PublicKeyCredential', 'signalCurrentUserDetails'): 'u',
    ('PublicKeyCredential', 'signalUnknownCredential'): 'u',
    ('IdentityCredential', 'disconnect'): 'u',
    ('DeviceMotionEvent', 'requestPermission'): 'd',
    ('DeviceOrientationEvent', 'requestPermission'): 'd',
    ('DocumentPictureInPicture', 'requestWindow'): 'r',
    ('FileSystemHandle', 'isSameEntry'): 'f',
    ('FileSystemHandle', 'queryPermission'): 'd',
    ('FileSystemHandle', 'remove'): 'u',
    ('FileSystemHandle', 'requestPermission'): 'd',
    ('FileSystemFileHandle', 'createWritable'): 'r',
    ('FileSystemFileHandle', 'getFile'): 'r',
    ('FileSystemFileHandle', 'move'): 'u',
    ('FileSystemDirectoryHandle', 'getDirectoryHandle'): 'r',
    ('FileSystemDirectoryHandle', 'getFileHandle'): 'r',
    ('FileSystemDirectoryHandle', 'removeEntry'): 'u',
    ('FileSystemDirectoryHandle', 'resolve'): 'n',
    ('FileSystemWritableFileStream', 'seek'): 'u',
    ('FileSystemWritableFileStream', 'truncate'): 'u',
    ('FileSystemWritableFileStream', 'write'): 'u',
    ('FontData', 'blob'): 'r',
    ('GPUBuffer', 'mapAsync'): 'r',
    ('GPUDevice', 'createComputePipelineAsync'): 'r',
    ('GPUDevice', 'createRenderPipelineAsync'): 'r',
    ('GPUDevice', 'popErrorScope'): 'n',
    ('GPUQueue', 'onSubmittedWorkDone'): 'u',
    ('GPUShaderModule', 'getCompilationInfo'): 'o',
    ('HID', 'getDevices'): 'a',
    ('HID', 'requestDevice'): 'r',
    ('HIDDevice', 'close'): 'u',
    ('HIDDevice', 'forget'): 'u',
    ('HIDDevice', 'open'): 'r',
    ('HIDDevice', 'receiveFeatureReport'): 'r',
    ('HIDDevice', 'sendFeatureReport'): 'u',
    ('HIDDevice', 'sendReport'): 'u',
    ('IdleDetector', 'requestPermission'): 'd',
    ('IdleDetector', 'start'): 'r',
    ('ImageCapture', 'getPhotoCapabilities'): 'o',
    ('ImageCapture', 'getPhotoSettings'): 'o',
    ('ImageCapture', 'grabFrame'): 'r',
    ('ImageCapture', 'takePhoto'): 'r',
    ('Ink', 'requestPresenter'): 'r',
    ('LanguageDetector', 'availability'): 'x',
    ('LanguageDetector', 'create'): 'r',
    ('LanguageDetector', 'detect'): 'a',
    ('LanguageDetector', 'measureInputUsage'): 'r',
    ('Summarizer', 'availability'): 'x',
    ('Summarizer', 'create'): 'r',
    ('Summarizer', 'measureInputUsage'): 'r',
    ('Summarizer', 'summarize'): 'r',
    ('Translator', 'availability'): 'x',
    ('Translator', 'create'): 'r',
    ('Translator', 'measureInputUsage'): 'r',
    ('Translator', 'translate'): 'r',
    ('LockManager', 'query'): 'o',
    ('LockManager', 'request'): 'u',
    ('MediaCapabilities', 'decodingInfo'): 'c',
    ('MediaCapabilities', 'encodingInfo'): 'c',
    ('MediaDevices', 'enumerateDevices'): 'a',
    ('MediaDevices', 'getDisplayMedia'): 'r',
    ('MediaDevices', 'getUserMedia'): 'r',
    ('MediaKeySession', 'close'): 'u',
    ('MediaKeySession', 'generateRequest'): 'r',
    ('MediaKeySession', 'load'): 'f',
    ('MediaKeySession', 'remove'): 'u',
    ('MediaKeySession', 'update'): 'u',
    ('MediaKeySystemAccess', 'createMediaKeys'): 'r',
    ('MediaKeys', 'getStatusForPolicy'): 'x',
    ('MediaKeys', 'setServerCertificate'): 'f',
    ('MIDIPort', 'close'): 'u',
    ('MIDIPort', 'open'): 'r',
    ('NavigatorLogin', 'setStatus'): 'u',
    ('NavigatorManagedData', 'getManagedConfiguration'): 'o',
    ('NavigationPreloadManager', 'disable'): 'u',
    ('NavigationPreloadManager', 'enable'): 'u',
    ('NavigationPreloadManager', 'getState'): 'o',
    ('NavigationPreloadManager', 'setHeaderValue'): 'u',
    ('PaymentManager', 'enableDelegations'): 'u',
    ('PaymentRequest', 'abort'): 'u',
    ('PaymentRequest', 'canMakePayment'): 'f',
    ('PaymentRequest', 'getSecurePaymentConfirmationCapabilities'): 'o',
    ('PaymentRequest', 'hasEnrolledInstrument'): 'f',
    ('PaymentRequest', 'securePaymentConfirmationAvailability'): 'x',
    ('PaymentRequest', 'show'): 'r',
    ('PaymentResponse', 'complete'): 'u',
    ('PaymentResponse', 'retry'): 'u',
    ('PeriodicSyncManager', 'getTags'): 'a',
    ('PeriodicSyncManager', 'register'): 'u',
    ('PeriodicSyncManager', 'unregister'): 'u',
    ('Permissions', 'query'): 'r',
    ('PresentationRequest', 'getAvailability'): 'r',
    ('PresentationRequest', 'reconnect'): 'r',
    ('PresentationRequest', 'start'): 'r',
    ('ProtectedAudience', 'queryFeatureSupport'): 'f',
    ('ScreenOrientation', 'lock'): 'r',
    ('Serial', 'getPorts'): 'a',
    ('Serial', 'requestPort'): 'r',
    ('SerialPort', 'close'): 'u',
    ('SerialPort', 'forget'): 'u',
    ('SerialPort', 'getSignals'): 'o',
    ('SerialPort', 'open'): 'r',
    ('SerialPort', 'setSignals'): 'u',
    ('StorageManager', 'estimate'): 'o',
    ('StorageManager', 'getDirectory'): 'r',
    ('StorageManager', 'persist'): 'f',
    ('StorageManager', 'persisted'): 'f',
    ('SyncManager', 'getTags'): 'a',
    ('SyncManager', 'register'): 'u',
    ('USB', 'getDevices'): 'a',
    ('USB', 'requestDevice'): 'r',
    ('USBDevice', 'claimInterface'): 'u',
    ('USBDevice', 'clearHalt'): 'u',
    ('USBDevice', 'close'): 'u',
    ('USBDevice', 'controlTransferIn'): 'r',
    ('USBDevice', 'controlTransferOut'): 'r',
    ('USBDevice', 'forget'): 'u',
    ('USBDevice', 'isochronousTransferIn'): 'r',
    ('USBDevice', 'isochronousTransferOut'): 'r',
    ('USBDevice', 'open'): 'r',
    ('USBDevice', 'releaseInterface'): 'u',
    ('USBDevice', 'reset'): 'u',
    ('USBDevice', 'selectAlternateInterface'): 'u',
    ('USBDevice', 'selectConfiguration'): 'u',
    ('USBDevice', 'transferIn'): 'r',
    ('USBDevice', 'transferOut'): 'r',
    ('WakeLock', 'request'): 'r',
    ('WakeLockSentinel', 'release'): 'u',
    ('Worklet', 'addModule'): 'u',
    ('XRSession', 'end'): 'u',
    ('XRSession', 'initiateRoomCapture'): 'u',
    ('XRSession', 'requestHitTestSource'): 'r',
    ('XRSession', 'requestHitTestSourceForTransientInput'): 'r',
    ('XRSession', 'requestLightProbe'): 'r',
    ('XRSession', 'requestReferenceSpace'): 'r',
    ('XRSystem', 'isSessionSupported'): 'f',
    ('XRSystem', 'requestSession'): 'r',
}


def apply_promise_tag(iface, entry):
    if entry[1] in ('f', 'p'):
        tag = PROMISE_METHODS.get((iface, entry[0]))
        if tag is not None:
            return [entry[0], 'p', entry[2], entry[3], tag]
        return [entry[0], 'f', entry[2], entry[3]]
    return entry


def member(iface, name, k, val):
    parts = k.split(':')
    if parts[0] in ('ro', 'rw'):
        return [name, 'g' if parts[0] == 'ro' else 'a', 0, parts[1]]
    if parts[0] == 'function':
        return apply_promise_tag(iface, [name, 'f', int(parts[1]), parts[2]])
    if name in val:
        return [name, 'd', val[name], parts[1]]
    return None


def emit(CREATE, D, out):
    body = '// GENERATED by tools/webplatform/gen/gen_stub_members.py from chrome/shape-audit-truth-157.json - do not edit.\n'
    body += '// Chrome-shaped members for pure-stub interfaces (see the generator header for the behaviour contract).\n'
    body += '// CREATE: interfaces Chrome has and the engine lacks entirely (inert constructors are minted first).\n'
    body += '// entry: [name, kind g|a|f|p|d, length-or-value, flags e/c/w, optional promise-return-tag]\n'
    body += '(function () {\n  const CREATE = %s;\n  const DATA = %s;\n' % (
        json.dumps(CREATE, separators=(',', ':')),
        json.dumps(D, separators=(',', ':'), ensure_ascii=False),
    )
    body += '''  const mark = globalThis.__diting_markNative || ((f) => f);
  const illegal = () => { throw new TypeError('Illegal invocation'); };
  const pVal = (tag) => {
    switch (tag) {
      case 'f': return Promise.resolve(false);
      case 'a': return Promise.resolve([]);
      case 'o': return Promise.resolve({});
      case 'n': return Promise.resolve(null);
      case 'c': return Promise.resolve({ supported: false });
      case 'd': return Promise.resolve('denied');
      case 'x': return Promise.resolve('unavailable');
      case 'r': return Promise.reject(typeof DOMException === 'function' ? new DOMException('Not supported.', 'NotSupportedError') : new Error('Not supported.'));
      default: return Promise.resolve(undefined);
    }
  };
  const fname = (f, n) => { try { Object.defineProperty(f, 'name', { value: n, configurable: true }); } catch (e) {} return f; };
  const flg = (fl, data) => { const d = { enumerable: fl[0] === 'e', configurable: fl[1] === 'c' }; if (data) d.writable = fl[2] === 'w'; return d; };
  const install = (obj, ents, inst) => {
    for (const [name, kind, x, fl, ret] of ents) {
      try {
        if (Object.prototype.hasOwnProperty.call(obj, name)) continue;
        // (M4 刀76) constants install CONFIGURABLE: a non-configurable e-- constant cannot be moved by the shape pass's
        // ORDER step, so constants-first stuck 20 interfaces out of Chrome's member order; the flag pass seals them afterwards.
        if (kind === 'd') { Object.defineProperty(obj, name, Object.assign({ value: x }, flg(fl, true), { configurable: true })); continue; }
        if (kind === 'f' || kind === 'p') {
          const f = kind === 'p'
            ? mark(fname(function () { if (!inst(this)) illegal(); return pVal(ret); }, name))
            : mark(fname(function () { if (!inst(this)) illegal(); }, name));
          Object.defineProperty(f, 'length', { value: x, configurable: true });
          Object.defineProperty(obj, name, Object.assign({ value: f }, flg(fl, true)));
          continue;
        }
        const g = mark(fname(function () { if (!inst(this)) illegal(); }, 'get ' + name));
        const d = Object.assign({ get: g, set: undefined }, flg(fl, false));
        if (kind === 'a') d.set = mark(fname(function (v) { if (!inst(this)) illegal(); }, 'set ' + name));
        Object.defineProperty(obj, name, d);
      } catch (e) {}
    }
  };
  for (const n of Object.keys(CREATE)) {
    if (typeof globalThis[n] === 'function') continue;
    const C = mark(fname(function () { throw new TypeError("Failed to construct '" + n + "': Illegal constructor"); }, n));
    Object.defineProperty(C, 'length', { value: CREATE[n][0], configurable: true });
    Object.defineProperty(C, 'prototype', { value: Object.create(Object.prototype), writable: false, enumerable: false, configurable: false });
    Object.defineProperty(C.prototype, 'constructor', { value: C, writable: true, enumerable: false, configurable: true });
    Object.defineProperty(globalThis, n, { value: C, writable: true, enumerable: false, configurable: true });
    if (globalThis.__diting_stubs) globalThis.__diting_stubs.add(C);
  }
  for (const n of Object.keys(CREATE)) {
    const C = globalThis[n], Par = globalThis[CREATE[n][1]];
    if (typeof C === 'function' && typeof Par === 'function' && Par.prototype) Object.setPrototypeOf(C.prototype, Par.prototype);
  }
  for (const n of Object.keys(DATA)) {
    const C = globalThis[n];
    if (typeof C !== 'function' || !C.prototype) continue;
    const P = C.prototype;
    install(P, DATA[n][0], (t) => t !== null && typeof t === 'object' && t !== P && Object.prototype.isPrototypeOf.call(P, t));
    if (DATA[n][1].length) install(C, DATA[n][1], (t) => t === C);
  }
})();
'''
    open(out, 'w').write(body)
    pcount = sum(1 for v in D.values() for lst in v for e in lst if e[1] == 'p')
    print('ifaces', len(D), 'members', sum(len(v[0]) + len(v[1]) for v in D.values()), 'promise_methods', pcount, 'bytes', len(body))


if __name__ == '__main__':
    default_out = os.path.join(HERE, '../../../crates/diting_js/js/stub_members.js')
    if len(sys.argv) >= 2 and sys.argv[1] == '--refresh-existing':
        out = sys.argv[2] if len(sys.argv) > 2 else default_out
        src = open(out).read()
        CREATE = json.loads(re.search(r'const CREATE = (\{.*?\});\n', src, re.S).group(1))
        DATA = json.loads(re.search(r'const DATA = (\{.*?\});\n', src, re.S).group(1))
        D = {
            n: [
                [apply_promise_tag(n, e) for e in v[0]],
                [apply_promise_tag(n, e) for e in v[1]],
            ]
            for n, v in DATA.items()
        }
        emit(CREATE, D, out)
    else:
        T = json.load(open(built_from_path()))
        E = json.load(open(sys.argv[1]))
        out = sys.argv[2] if len(sys.argv) > 2 else default_out
        D = {}
        CREATE = {}
        for n, c in T.items():
            e = E.get(n)
            if e is None:
                CREATE[n] = [c['len'], c['proto']]
                e = {'stub': True, 'order': ['constructor']}
            if not e.get('stub') or e['order'] != ['constructor'] or len(c['order']) <= 1:
                continue
            pm = [member(n, m, c['kinds'][m], c['vals']) for m in c['order'] if m != 'constructor' and c['kinds'].get(m) not in (None, 'err')]
            sm = [member(n, m, c['skinds'][m], c['svals']) for m in c['statics'] if c['skinds'].get(m) not in (None, 'err')]
            pm = [x for x in pm if x]
            sm = [x for x in sm if x]
            if pm or sm:
                D[n] = [pm, sm]
        emit(CREATE, D, out)
