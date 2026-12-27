//! JavaScript document-start bootstrap and RemoteValue serializer helpers for
//! `bidi::remote_value`.
//!
//! Kept in a dedicated submodule so both `remote_value.rs` and this file stay
//! well below the workspace production line-count ratchet.

/// Privileged document-start bootstrap installed on every BiDi browsing context
/// (`PageOp::AddInitScript` with identifier `"__diting_bidi_bootstrap"`).
///
/// Captures pristine JS & DOM built-ins BEFORE any page script runs, wraps
/// `Proxy` / `Proxy.revocable` for `type: "proxy"` detection, installs the
/// pristine `__bidiSer` / `__bidiToJson` serializer on `wdReg`, and installs
/// the structured BiDi `console` + uncaught-error bridge.
const BIDI_BOOTSTRAP_JS_HEAD: &str = r#"(function(){
var __c = globalThis.__diting_cdp;
if (__c) {
  if (!__c.wdReg) {
    __c.wdReg = { next: 1, map: Object.create(null), rev: new WeakMap() };
  }
  if (!__c.wdReg.__bidiEmit && typeof __c.mintEventEmitter === 'function') {
    __c.wdReg.__bidiEmit = __c.mintEventEmitter();
  }
}
if (!(globalThis.__diting_bidi_handles instanceof Map)) {
  var __m = new Map();
  __m.__next = 1;
  try {
    Object.defineProperty(globalThis, '__diting_bidi_handles', {
      value: __m, writable: true, enumerable: false, configurable: true
    });
  } catch (e) {
    globalThis.__diting_bidi_handles = __m;
  }
}
if (!__c || !__c.wdReg || __c.wdReg.__bidiBooted) return;
var __wd = __c.wdReg;
__wd.__bidiBooted = true;

var _O = Object;
var _OCreate = _O.create;
var _ODef = _O.defineProperty;
var _OKeys = _O.keys;
var _OGopd = _O.getOwnPropertyDescriptor;
var _OGpo = _O.getPrototypeOf;
var _OIs = _O.is;
var _OToStr = _O.prototype.toString;
var _AIsArr = Array.isArray;
var _Map = Map;
var _MapGet = _Map.prototype.get;
var _MapSet = _Map.prototype.set;
var _MapHas = _Map.prototype.has;
var _MapDel = _Map.prototype.delete;
var _MapForEach = _Map.prototype.forEach;
var _MapSizeD = _OGopd(_Map.prototype, 'size');
var _MapSizeGet = _MapSizeD && _MapSizeD.get;
var _Set = Set;
var _SetAdd = _Set.prototype.add;
var _SetHas = _Set.prototype.has;
var _SetForEach = _Set.prototype.forEach;
var _SetSizeD = _OGopd(_Set.prototype, 'size');
var _SetSizeGet = _SetSizeD && _SetSizeD.get;
var _WMap = WeakMap;
var _WMapGet = _WMap.prototype.get;
var _WMapSet = _WMap.prototype.set;
var _WMapHas = _WMap.prototype.has;
var _WSet = WeakSet;
var _WSetAdd = _WSet.prototype.add;
var _WSetHas = _WSet.prototype.has;
var _Date = Date;
var _DateGetTime = _Date.prototype.getTime;
var _DateToISO = _Date.prototype.toISOString;
var _RegExp = RegExp;
var _RxSrcD = _OGopd(_RegExp.prototype, 'source');
var _RxSrcGet = _RxSrcD && _RxSrcD.get;
var _RxFlgD = _OGopd(_RegExp.prototype, 'flags');
var _RxFlgGet = _RxFlgD && _RxFlgD.get;
var _Promise = Promise;
var _PromiseProto = _Promise.prototype;
var _BigInt = BigInt;
var _BigIntToStr = _BigInt.prototype.toString;
var _Error = Error;
var _ErrorProto = _Error.prototype;
var _DomExcProto = typeof DOMException === 'function' ? DOMException.prototype : null;
var _SymToStr = Symbol.prototype.toString;
var _AB = ArrayBuffer;
var _ABIsView = _AB.isView;
var _ABLenD = _OGopd(_AB.prototype, 'byteLength');
var _ABLenGet = _ABLenD && _ABLenD.get;
var _NumIsNaN = Number.isNaN;
var _NumIsFin = Number.isFinite;
var _NumToStr = Number.prototype.toString;
var _StrCharCodeAt = String.prototype.charCodeAt;
var _StrSlice = String.prototype.slice;
var _StrSplit = String.prototype.split;
var _StrLower = String.prototype.toLowerCase;
var _StrTrim = String.prototype.trim;
var _StrIndexOf = String.prototype.indexOf;
var _StrLastIndexOf = String.prototype.lastIndexOf;
var _MathMax = Math.max;
var _ParseInt = parseInt;
var _FnCall = Function.prototype.call;
var _FnApply = Function.prototype.apply;
var _Function = Function;
var _ReflectConstruct = Reflect.construct;
var _EvalFn = globalThis.eval;
var _ReportError = typeof globalThis.reportError === 'function' ? globalThis.reportError : null;
var _OrigSetTimeout = typeof globalThis.setTimeout === 'function' ? globalThis.setTimeout : null;
var _PerfNow = (typeof performance === 'object' && performance && typeof performance.now === 'function')
  ? performance.now.bind(performance)
  : function(){ return _Date.now(); };
var _GenProto = null;
var _AsyncGenProto = null;
try { _GenProto = _OGpo((function*(){})()); } catch (e) {}
try { _AsyncGenProto = _OGpo((async function*(){})()); } catch (e) {}

var _proxies = new _WSet();
var _OrigProxy = globalThis.Proxy;
var _WrapProxy = null;
function _wrapProxyOn(win) {
  if (!win || typeof win.Proxy !== 'function' || typeof _OrigProxy !== 'function') return null;
  var origP = win.Proxy;
  if (origP === _WrapProxy) return _WrapProxy;
  var origRev = origP.revocable;
  var wrapped = new _OrigProxy(origP, {
    construct: function(t, args, nt) {
      var p = _ReflectConstruct(t, args, nt === wrapped ? t : nt);
      try { _FnCall.call(_WSetAdd, _proxies, p); } catch (e) {}
      return p;
    }
  });
  if (typeof origRev === 'function') {
    _ODef(wrapped, 'revocable', {
      value: function revocable(t, h) {
        var r = origRev(t, h);
        if (r && r.proxy) { try { _FnCall.call(_WSetAdd, _proxies, r.proxy); } catch (e) {} }
        return r;
      },
      writable: true, enumerable: false, configurable: true
    });
  }
  try { win.Proxy = wrapped; } catch (e) {}
  return wrapped;
}
_WrapProxy = _wrapProxyOn(globalThis);

function _gget(ctor, prop) {
  try {
    var d = ctor && ctor.prototype && _OGopd(ctor.prototype, prop);
    return d && d.get ? d.get : null;
  } catch (e) { return null; }
}
var _NodeProto = globalThis.Node ? globalThis.Node.prototype : null;
var _gNodeType = _gget(globalThis.Node, 'nodeType');
var _gNodeName = _gget(globalThis.Node, 'nodeName');
var _gNodeValue = _gget(globalThis.Node, 'nodeValue');
var _gChildNodes = _gget(globalThis.Node, 'childNodes');
var _gOwnerDoc = _gget(globalThis.Node, 'ownerDocument');
var _gLocalName = _gget(globalThis.Element, 'localName') || _gget(globalThis.Node, 'localName');
var _gTagName = _gget(globalThis.Element, 'tagName');
var _gNsURI = _gget(globalThis.Element, 'namespaceURI') || _gget(globalThis.Node, 'namespaceURI');
var _gAttrs = _gget(globalThis.Element, 'attributes');
var _gShadowRoot = _gget(globalThis.Element, 'shadowRoot');
var _gAttrNodeType = _gget(globalThis.Attr, 'nodeType');
var _gAttrLocal = _gget(globalThis.Attr, 'localName');
var _gAttrName = _gget(globalThis.Attr, 'name');
var _gAttrNs = _gget(globalThis.Attr, 'namespaceURI');
var _gAttrVal = _gget(globalThis.Attr, 'value');
var _gSrMode = _gget(globalThis.ShadowRoot, 'mode');
var _gDtName = _gget(globalThis.DocumentType, 'name');
var _gDtPub = _gget(globalThis.DocumentType, 'publicId');
var _gDtSys = _gget(globalThis.DocumentType, 'systemId');
var _gDocView = _gget(globalThis.Document, 'defaultView');
var _gNlLen = _gget(globalThis.NodeList, 'length');
var _gHcLen = _gget(globalThis.HTMLCollection, 'length');
var _gNnmLen = _gget(globalThis.NamedNodeMap, 'length');

var __B = _OCreate(null);
__B.ObjectCreate = _OCreate;
__B.ObjectDefineProperty = _ODef;
__B.ObjectKeys = _OKeys;
__B.ObjectGetOwnPropertyDescriptor = _OGopd;
__B.ObjectGetPrototypeOf = _OGpo;
__B.ObjectIs = _OIs;
__B.ObjectToString = _OToStr;
__B.ArrayIsArray = _AIsArr;
__B.Map = _Map;
__B.MapGet = _MapGet;
__B.MapSet = _MapSet;
__B.MapHas = _MapHas;
__B.MapDelete = _MapDel;
__B.MapForEach = _MapForEach;
__B.Set = _Set;
__B.SetAdd = _SetAdd;
__B.SetHas = _SetHas;
__B.SetForEach = _SetForEach;
__B.WeakMap = _WMap;
__B.WeakMapGet = _WMapGet;
__B.WeakMapSet = _WMapSet;
__B.WeakSet = _WSet;
__B.WeakSetAdd = _WSetAdd;
__B.WeakSetHas = _WSetHas;
__B.Date = _Date;
__B.RegExp = _RegExp;
__B.BigInt = _BigInt;
__B.Error = _Error;
__B.SymbolToString = _SymToStr;
__B.PromiseThen = _PromiseProto.then;
__B.FnCall = _FnCall;
__B.FnApply = _FnApply;
__B.gNodeType = _gNodeType;
__B.gTextContent = _gget(globalThis.Node, 'textContent');
__B.gLocalName = _gLocalName;
__B.gElChildren = _gget(globalThis.Element, 'children');
__B.gDfChildren = _gget(globalThis.DocumentFragment, 'children');
__B.gInnerText = _gget(globalThis.HTMLElement, 'innerText');
__B.elQsa = globalThis.Element && globalThis.Element.prototype && globalThis.Element.prototype.querySelectorAll;
__B.dfQsa = globalThis.DocumentFragment && globalThis.DocumentFragment.prototype && globalThis.DocumentFragment.prototype.querySelectorAll;
__B.docQsa = globalThis.Document && globalThis.Document.prototype && globalThis.Document.prototype.querySelectorAll;
__B.docEval = globalThis.Document && globalThis.Document.prototype && globalThis.Document.prototype.evaluate;
__B.evalFn = _EvalFn;
__B.Function = _Function;
__B.reportError = _ReportError;
__B.proxies = _proxies;
__wd.__bidiBuiltins = __B;

var __hMaps = _OCreate(null);
__wd.__bidiHandleMaps = __hMaps;
__wd.__bidiHandleSeq = 1;
function __getRealmHandles(bucket) {
  var key = bucket || '__main__';
  if (key === '__main__') return globalThis.__diting_bidi_handles;
  var m = __hMaps[key];
  if (!m) { m = new _Map(); __hMaps[key] = m; }
  return m;
}
function __allocHandle(v, bucket) {
  var m = __getRealmHandles(bucket);
  var seq = __wd.__bidiHandleSeq++;
  var id = 'bh-' + seq;
  _FnCall.call(_MapSet, m, id, v);
  return id;
}
__wd.__bidiGetRealmHandles = __getRealmHandles;
__wd.__bidiAllocHandle = __allocHandle;

function _safeCall(fn, target) {
  try { return _FnCall.call(fn, target); } catch (e) { return undefined; }
}
function _protoHas(x, targetProto) {
  if (!targetProto) return false;
  try {
    var p = _OGpo(x);
    var hops = 0;
    while (p && hops < 32) {
      if (p === targetProto) return true;
      p = _OGpo(p);
      hops++;
    }
  } catch (e) {}
  return false;
}
function _regNode(el) {
  if (!el || typeof el !== 'object') return null;
  var c = globalThis.__diting_cdp;
  var bid = 0;
  if (c && typeof c.backendIdForNode === 'function') {
    try { bid = c.backendIdForNode(el, 1) | 0; } catch (e) { bid = 0; }
  }
  if (bid > 0) {
    var bmap = __wd.byBid || (__wd.byBid = _OCreate(null));
    if (bmap[bid]) return bmap[bid];
    var id = _FnCall.call(_WMapGet, __wd.rev, el);
    if (!id) {
      id = 'el-' + (__wd.next++);
      var canon = el;
      if (c && typeof c.wrapNodeByBackendId === 'function') {
        try { canon = c.wrapNodeByBackendId(bid) || el; } catch (e) { canon = el; }
      }
      __wd.map[id] = canon;
      _FnCall.call(_WMapSet, __wd.rev, canon, id);
      if (canon !== el) _FnCall.call(_WMapSet, __wd.rev, el, id);
    }
    bmap[bid] = id;
    return id;
  }
  var id2 = _FnCall.call(_WMapGet, __wd.rev, el);
  if (!id2) {
    id2 = 'el-' + (__wd.next++);
    __wd.map[id2] = el;
    _FnCall.call(_WMapSet, __wd.rev, el, id2);
  }
  return id2;
}
__wd.__bidiRegNode = _regNode;

var _PLATFORM_TAGS = _OCreate(null);
var _ptNames = [
  'Location', 'URL', 'URLSearchParams', 'Event', 'CustomEvent', 'UIEvent',
  'MouseEvent', 'KeyboardEvent', 'PointerEvent', 'FocusEvent', 'InputEvent',
  'ErrorEvent', 'MessageEvent', 'PromiseRejectionEvent', 'HashChangeEvent',
  'PopStateEvent', 'StorageEvent', 'ProgressEvent', 'CloseEvent',
  'HTMLAllCollection', 'DOMImplementation', 'CSSStyleSheet', 'CSSStyleDeclaration',
  'StyleSheetList', 'MediaList', 'NamedNodeMap', 'DOMTokenList', 'DOMStringMap',
  'DOMRect', 'DOMRectReadOnly', 'DOMMatrix', 'DOMPoint', 'DOMQuad',
  'History', 'Navigator', 'Screen', 'Storage', 'Performance', 'PerformanceEntry',
  'Headers', 'Request', 'Response', 'AbortSignal', 'AbortController',
  'MutationObserver', 'MutationRecord', 'ResizeObserver', 'IntersectionObserver',
  'XMLHttpRequest', 'WebSocket', 'Blob', 'File', 'FileList', 'FormData',
  'Selection', 'Range', 'StaticRange', 'Crypto', 'SubtleCrypto',
  'ReadableStream', 'WritableStream', 'TransformStream', 'MessageChannel',
  'MessagePort', 'BroadcastChannel', 'Worker', 'CanvasRenderingContext2D',
  'ImageData', 'Path2D', 'AudioContext', 'MediaQueryList', 'VisualViewport',
  'Clipboard', 'Permissions', 'UserActivation', 'FontFace', 'FontFaceSet',
  'CustomElementRegistry', 'ElementInternals', 'TreeWalker', 'NodeIterator',
  'XPathResult', 'XPathEvaluator', 'DOMParser', 'XMLSerializer'
];
for (var _pi = 0; _pi < _ptNames.length; _pi++) {
  _PLATFORM_TAGS['[object ' + _ptNames[_pi] + ']'] = 1;
}

function _escStr(s) {
  var out = '"';
  var len = s.length;
  var last = 0;
  for (var i = 0; i < len; i++) {
    var ch = _FnCall.call(_StrCharCodeAt, s, i);
    var rep = null;
    if (ch === 34) rep = '\\"';
    else if (ch === 92) rep = '\\\\';
    else if (ch === 8) rep = '\\b';
    else if (ch === 12) rep = '\\f';
    else if (ch === 10) rep = '\\n';
    else if (ch === 13) rep = '\\r';
    else if (ch === 9) rep = '\\t';
    else if (ch < 32) {
      var hx = _FnCall.call(_NumToStr, ch, 16);
      rep = (ch < 16 ? '\\u000' : '\\u00') + hx;
    } else if (ch >= 0xD800 && ch <= 0xDBFF) {
      if (i + 1 < len) {
        var ch2 = _FnCall.call(_StrCharCodeAt, s, i + 1);
        if (ch2 >= 0xDC00 && ch2 <= 0xDFFF) { i++; continue; }
      }
      rep = '\\u' + _FnCall.call(_NumToStr, ch, 16);
    } else if (ch >= 0xDC00 && ch <= 0xDFFF) {
      rep = '\\u' + _FnCall.call(_NumToStr, ch, 16);
    }
    if (rep !== null) {
      if (i > last) out += _FnCall.call(_StrSlice, s, last, i);
      out += rep;
      last = i + 1;
    }
  }
  if (last < len) out += _FnCall.call(_StrSlice, s, last);
  return out + '"';
}

function __toJson(v) {
  if (v === null) return 'null';
  var t = typeof v;
  if (t === 'boolean') return v ? 'true' : 'false';
  if (t === 'number') return _NumIsFin(v) ? ('' + v) : 'null';
  if (t === 'string') return _escStr(v);
  if (_AIsArr(v)) {
    var ao = '[';
    for (var i = 0; i < v.length; i++) {
      if (i > 0) ao += ',';
      ao += __toJson(v[i]);
    }
    return ao + ']';
  }
  var ks = _OKeys(v);
  var oo = '{';
  var first = true;
  for (var ki = 0; ki < ks.length; ki++) {
    var k = ks[ki];
    var kv = v[k];
    if (kv === undefined) continue;
    if (!first) oo += ',';
    first = false;
    oo += _escStr(k) + ':' + __toJson(kv);
  }
  return oo + '}';
}
__wd.__bidiToJson = __toJson;

function __ser(v, opts) {
  var o = opts || _OCreate(null);
  var maxDepth = (o.maxDepth === undefined || o.maxDepth === null)
    ? 512
    : (o.maxDepth < 0 ? 0 : (o.maxDepth > 512 ? 512 : (o.maxDepth - (o.maxDepth % 1))));
  var maxDomDepth = (o.maxDomDepth === undefined)
    ? 0
    : (o.maxDomDepth === null ? 64 : (o.maxDomDepth < 0 ? 0 : (o.maxDomDepth > 64 ? 64 : (o.maxDomDepth - (o.maxDomDepth % 1)))));
  var includeShadow = o.includeShadowTree || 'none';
  var ownership = o.ownership || 'none';
  var ctxId = o.contextId || '';
  var topCtxId = o.topContextId || ctxId;
  var bucket = o.handleBucket || '__main__';
  var known = new _Map();
  var nextIid = 1;
  var frameWins = null;

  function mkObj() { return _OCreate(null); }

  function loadFrames() {
    if (frameWins !== null) return frameWins;
    frameWins = [];
    var c = globalThis.__diting_cdp;
    if (!c || typeof c.listFrames !== 'function' || typeof c.findIframeById !== 'function') return frameWins;
    var fs = null;
    try { fs = c.listFrames(); } catch (e) { fs = null; }
    if (!fs || !fs.length) return frameWins;
    for (var fi = 0; fi < fs.length; fi++) {
      var fid = fs[fi] && fs[fi].frameId;
      if (!fid) continue;
      var fe = null;
      try { fe = c.findIframeById(fid); } catch (e) { fe = null; }
      if (!fe) continue;
      var h = null;
      try { h = c.iframeHandles ? c.iframeHandles(fe, true) : null; } catch (e) { h = null; }
      var cw = null;
      try { cw = fe.contentWindow; } catch (e) { cw = null; }
      frameWins[frameWins.length] = [cw, h ? h.win : null, fid];
    }
    return frameWins;
  }

  var _popupWinCtx = __wd.__bidiPopupWins || (__wd.__bidiPopupWins = new _WMap());
  function matchWinCtx(x) {
    if (x === globalThis) return topCtxId;
    try {
      var pcid = _FnCall.call(_WMapGet, _popupWinCtx, x);
      if (pcid) return pcid;
    } catch (e) {}
    var fw = loadFrames();
    for (var i = 0; i < fw.length; i++) {
      if ((fw[i][0] && x === fw[i][0]) || (fw[i][1] && x === fw[i][1])) return fw[i][2];
    }
    return null;
  }

  function matchFrameLocation(x) {
    try { if (x === globalThis.location) return true; } catch (e) {}
    var fw = loadFrames();
    for (var i = 0; i < fw.length; i++) {
      try { if (fw[i][0] && x === fw[i][0].location) return true; } catch (e) {}
      try { if (fw[i][1] && x === fw[i][1].location) return true; } catch (e) {}
    }
    return false;
  }

  function getShadowRootOf(el) {
    var d = _OGopd(el, '_shadowRoot');
    if (d && d.value && typeof d.value === 'object') return d.value;
    var c = globalThis.__diting_cdp;
    if (c && typeof c.callInFrame === 'function') {
      var od = _gOwnerDoc ? _safeCall(_gOwnerDoc, el) : null;
      if (!od) { try { od = el.ownerDocument; } catch (e) {} }
      var ow = od && _gDocView ? _safeCall(_gDocView, od) : null;
      if (!ow && od) { try { ow = od.defaultView; } catch (e) {} }
      if (ow && ow !== globalThis) {
        try {
          var sr0 = c.callInFrame(ow, 'function(){return this.shadowRoot;}', el, []);
          var d2 = _OGopd(el, '_shadowRoot');
          if (d2 && d2.value && typeof d2.value === 'object') return d2.value;
          if (sr0 && typeof sr0 === 'object') return sr0;
        } catch (e) {}
      }
    }
    var sr = _gShadowRoot ? _safeCall(_gShadowRoot, el) : null;
    d = _OGopd(el, '_shadowRoot');
    if (d && d.value && typeof d.value === 'object') return d.value;
    return (sr && typeof sr === 'object') ? sr : null;
  }

  function getShadowMode(sr) {
    var m = _gSrMode ? _safeCall(_gSrMode, sr) : undefined;
    if (m === 'open' || m === 'closed') return m;
    var d = _OGopd(sr, 'mode');
    if (d && (d.value === 'open' || d.value === 'closed')) return d.value;
    try {
      var m2 = sr.mode;
      if (m2 === 'open' || m2 === 'closed') return m2;
    } catch (e) {}
    return null;
  }

  function checkDup(x) {
    if (!_FnCall.call(_MapHas, known, x)) return null;
    var first = _FnCall.call(_MapGet, known, x);
    if (!first.internalId) {
      first.internalId = '' + (nextIid++);
    }
    var dup = mkObj();
    dup.type = first.type;
    dup.internalId = first.internalId;
    if (first.sharedId !== undefined) dup.sharedId = first.sharedId;
    return dup;
  }

  function regKnown(x, out) {
    _FnCall.call(_MapSet, known, x, out);
  }

  function getNodeTypeSafe(x, tag) {
    var nt = _gNodeType ? _safeCall(_gNodeType, x) : undefined;
    if (typeof nt === 'number' && nt >= 1 && nt <= 12) return nt;
    if (tag === '[object Attr]') {
      var ant = _gAttrNodeType ? _safeCall(_gAttrNodeType, x) : 2;
      if (typeof ant === 'number' && ant === 2) {
        if (!_gAttrName || typeof _safeCall(_gAttrName, x) === 'string') return 2;
      }
      return 0;
    }
    if (tag && tag !== '[object Object]' && !_protoHas(x, _NodeProto)) {
      var looksDomNode = tag === '[object Document]' || tag === '[object HTMLDocument]'
        || tag === '[object XMLDocument]' || tag === '[object ShadowRoot]'
        || tag === '[object DocumentFragment]' || tag === '[object Text]'
        || tag === '[object Comment]' || tag === '[object CDATASection]'
        || tag === '[object DocumentType]' || tag === '[object ProcessingInstruction]'
        || (_FnCall.call(_StrIndexOf, tag, '[object HTML') === 0 && _FnCall.call(_StrIndexOf, tag, 'Element]') !== -1)
        || (_FnCall.call(_StrIndexOf, tag, '[object SVG') === 0 && _FnCall.call(_StrIndexOf, tag, 'Element]') !== -1);
      if (looksDomNode) {
        try {
          var nt2 = x.nodeType;
          if (typeof nt2 === 'number' && nt2 >= 1 && nt2 <= 12 && typeof x.nodeName === 'string') return nt2;
        } catch (e) {}
      }
    }
    return 0;
  }

  function serNode(n, domDepth, isRoot, knownNt) {
    var dup = checkDup(n);
    if (dup) {
      if (isRoot && ownership === 'root') dup.handle = __allocHandle(n, bucket);
      return dup;
    }
    var out = mkObj();
    out.type = 'node';
    var sid = _regNode(n);
    if (sid) out.sharedId = sid;
    if (isRoot && ownership === 'root') out.handle = __allocHandle(n, bucket);
    regKnown(n, out);

    var nt = knownNt || getNodeTypeSafe(n, _safeCall(_OToStr, n) || '');
    var cn = _gChildNodes ? _safeCall(_gChildNodes, n) : null;
    if (!cn) { try { cn = n.childNodes; } catch (e) { cn = null; } }
    var cnLen = 0;
    if (cn) {
      var l0 = _gNlLen ? _safeCall(_gNlLen, cn) : undefined;
      cnLen = (typeof l0 === 'number') ? l0 : (typeof cn.length === 'number' ? cn.length : 0);
    }
    var nv = mkObj();
    nv.nodeType = nt;
    nv.childNodeCount = cnLen;

    var srMode = null;
    if (nt === 1) {
      var ln = _gLocalName ? _safeCall(_gLocalName, n) : undefined;
      if (typeof ln !== 'string' || !ln) {
        var tn = _gTagName ? _safeCall(_gTagName, n) : undefined;
        ln = typeof tn === 'string' ? _FnCall.call(_StrLower, tn) : '';
      }
      nv.localName = ln;
      var ns = _gNsURI ? _safeCall(_gNsURI, n) : undefined;
      if (ns === undefined) { try { ns = n.namespaceURI; } catch (e) { ns = null; } }
      nv.namespaceURI = (ns === undefined) ? null : ns;
      var attrs = mkObj();
      var al = _gAttrs ? _safeCall(_gAttrs, n) : null;
      if (!al) { try { al = n.attributes; } catch (e) { al = null; } }
      if (al) {
        var aLen = _gNnmLen ? _safeCall(_gNnmLen, al) : undefined;
        if (typeof aLen !== 'number') aLen = typeof al.length === 'number' ? al.length : 0;
        for (var ai = 0; ai < aLen; ai++) {
          var a = al[ai];
          if (!a) continue;
          var an = _gAttrName ? _safeCall(_gAttrName, a) : undefined;
          if (typeof an !== 'string') { try { an = a.name; } catch (e) { an = null; } }
          if (typeof an === 'string') {
            var av = _gAttrVal ? _safeCall(_gAttrVal, a) : undefined;
            if (av === undefined) { try { av = a.value; } catch (e) { av = ''; } }
            attrs[an] = av == null ? '' : ('' + av);
          }
        }
      }
      nv.attributes = attrs;
      var sr = getShadowRootOf(n);
      if (sr) {
        var hostSrMode = getShadowMode(sr) || 'open';
        var wantSrKids = (includeShadow === 'all') || (includeShadow === 'open' && hostSrMode === 'open');
        nv.shadowRoot = serNode(sr, wantSrKids ? domDepth : 0, false, 11);
      } else {
        nv.shadowRoot = null;
      }
    } else if (nt === 2) {
      var aln = _gAttrLocal ? _safeCall(_gAttrLocal, n) : undefined;
      if (typeof aln !== 'string') { try { aln = n.localName || n.name || ''; } catch (e) { aln = ''; } }
      var ans = _gAttrNs ? _safeCall(_gAttrNs, n) : undefined;
      if (ans === undefined) { try { ans = n.namespaceURI; } catch (e) { ans = null; } }
      var aval = _gAttrVal ? _safeCall(_gAttrVal, n) : undefined;
      if (aval === undefined) { try { aval = n.value; } catch (e) { aval = ''; } }
      nv.localName = '' + aln;
      nv.namespaceURI = (ans === undefined) ? null : ans;
      nv.nodeValue = aval == null ? '' : ('' + aval);
    } else if (nt === 3 || nt === 4 || nt === 7 || nt === 8) {
      var nval = _gNodeValue ? _safeCall(_gNodeValue, n) : undefined;
      if (nval === undefined) { try { nval = n.nodeValue; } catch (e) { nval = ''; } }
      nv.nodeValue = nval == null ? '' : ('' + nval);
    } else if (nt === 10) {
      var dn = _gDtName ? _safeCall(_gDtName, n) : undefined;
      var dp = _gDtPub ? _safeCall(_gDtPub, n) : undefined;
      var ds = _gDtSys ? _safeCall(_gDtSys, n) : undefined;
      nv.name = dn == null ? '' : ('' + dn);
      nv.publicId = dp == null ? '' : ('' + dp);
      nv.systemId = ds == null ? '' : ('' + ds);
    } else if (nt === 11) {
      srMode = getShadowMode(n);
      if (srMode) nv.mode = srMode;
    }

    var canHaveKids = (nt === 1 || nt === 9 || nt === 11);
    if (srMode) {
      canHaveKids = (includeShadow === 'all') || (includeShadow === 'open' && srMode === 'open');
    }
    if (canHaveKids && domDepth > 0) {
      var kids = [];
      for (var ci = 0; ci < cnLen; ci++) {
        kids[kids.length] = serNode(cn[ci], domDepth - 1, false, 0);
      }
      nv.children = kids;
    }
    out.value = nv;
    return out;
  }

  function ser(x, depth, isRoot) {
    if (x === undefined) { var uo = mkObj(); uo.type = 'undefined'; return uo; }
    if (x === null) { var no = mkObj(); no.type = 'null'; return no; }
    var t = typeof x;
    if (t === 'boolean') { var bo = mkObj(); bo.type = 'boolean'; bo.value = x; return bo; }
    if (t === 'string') { var sto = mkObj(); sto.type = 'string'; sto.value = x; return sto; }
    if (t === 'bigint') { var bio = mkObj(); bio.type = 'bigint'; bio.value = _FnCall.call(_BigIntToStr, x); return bio; }
    if (t === 'number') {
      var nmo = mkObj();
      nmo.type = 'number';
      if (_NumIsNaN(x)) nmo.value = 'NaN';
      else if (_OIs(x, -0)) nmo.value = '-0';
      else if (x === Infinity) nmo.value = 'Infinity';
      else if (x === -Infinity) nmo.value = '-Infinity';
      else nmo.value = x;
      return nmo;
    }
    if (t === 'symbol') {
      var so = mkObj();
      so.type = 'symbol';
      if (isRoot && ownership === 'root') so.handle = __allocHandle(x, bucket);
      return so;
    }
    if (t === 'function') {
      var fo = mkObj();
      fo.type = 'function';
      if (isRoot && ownership === 'root') fo.handle = __allocHandle(x, bucket);
      return fo;
    }
    // `document.all` has typeof === 'undefined' while !== undefined (HTMLDDA platform object).
    if (t === 'undefined') {
      var dda = mkObj();
      dda.type = 'object';
      if (isRoot && ownership === 'root') dda.handle = __allocHandle(x, bucket);
      return dda;
    }

    // Window / WindowProxy (checked before Proxy/toString to handle cross-origin WindowProxy safely).
    var wctx = matchWinCtx(x);
    if (wctx !== null) {
      var wo = mkObj();
      wo.type = 'window';
      var wv = mkObj();
      wv.context = wctx;
      wo.value = wv;
      if (isRoot && ownership === 'root') wo.handle = __allocHandle(x, bucket);
      return wo;
    }

    // Proxy check (before toString/Array so revoked proxies never throw).
    if (_FnCall.call(_WSetHas, _proxies, x)) {
      var pxo = mkObj();
      pxo.type = 'proxy';
      if (isRoot && ownership === 'root') pxo.handle = __allocHandle(x, bucket);
      return pxo;
    }

    var tag = '';
    try { tag = _FnCall.call(_OToStr, x); } catch (e) { tag = ''; }

    if (tag === '[object Window]') {
      var wo2 = mkObj();
      wo2.type = 'window';
      var wv2 = mkObj();
      wv2.context = ctxId;
      wo2.value = wv2;
      if (isRoot && ownership === 'root') wo2.handle = __allocHandle(x, bucket);
      return wo2;
    }

    // Real DOM Node (nt in 1..=12; rejects Object.create(HTMLElement.prototype) and plain objects).
    var nodeNt = getNodeTypeSafe(x, tag);
    if (nodeNt > 0) {
      return serNode(x, maxDomDepth, isRoot, nodeNt);
    }

    // Brand-checked built-ins (cross-realm + page-override safe).
    if (tag === '[object Generator]' || tag === '[object AsyncGenerator]'
        || _protoHas(x, _GenProto) || _protoHas(x, _AsyncGenProto)) {
      var go = mkObj();
      go.type = 'generator';
      if (isRoot && ownership === 'root') go.handle = __allocHandle(x, bucket);
      return go;
    }
    if (tag === '[object Promise]' || _protoHas(x, _PromiseProto)) {
      var po = mkObj();
      po.type = 'promise';
      if (isRoot && ownership === 'root') po.handle = __allocHandle(x, bucket);
      return po;
    }
    if (tag === '[object Error]' || tag === '[object DOMException]'
        || _protoHas(x, _ErrorProto) || _protoHas(x, _DomExcProto)) {
      var eo = mkObj();
      eo.type = 'error';
      if (isRoot && ownership === 'root') eo.handle = __allocHandle(x, bucket);
      return eo;
    }
    var isWM = tag === '[object WeakMap]';
    if (!isWM) { try { _FnCall.call(_WMapHas, x, null); isWM = true; } catch (e) {} }
    if (isWM) {
      var wmo = mkObj();
      wmo.type = 'weakmap';
      if (isRoot && ownership === 'root') wmo.handle = __allocHandle(x, bucket);
      return wmo;
    }
    var isWS = tag === '[object WeakSet]';
    if (!isWS) { try { _FnCall.call(_WSetHas, x, null); isWS = true; } catch (e) {} }
    if (isWS) {
      var wso = mkObj();
      wso.type = 'weakset';
      if (isRoot && ownership === 'root') wso.handle = __allocHandle(x, bucket);
      return wso;
    }
    var dtMs = undefined;
    try { dtMs = _FnCall.call(_DateGetTime, x); } catch (e) { dtMs = undefined; }
    if (typeof dtMs === 'number') {
      var do_ = mkObj();
      do_.type = 'date';
      do_.value = _NumIsNaN(dtMs) ? 'Invalid Date' : _FnCall.call(_DateToISO, x);
      if (isRoot && ownership === 'root') do_.handle = __allocHandle(x, bucket);
      return do_;
    }
    var rxSrc = undefined;
    if (_RxSrcGet) { try { rxSrc = _FnCall.call(_RxSrcGet, x); } catch (e) { rxSrc = undefined; } }
    if (typeof rxSrc === 'string') {
      var rxFlg = _RxFlgGet ? _safeCall(_RxFlgGet, x) : '';
      var ro = mkObj();
      ro.type = 'regexp';
      var rv = mkObj();
      rv.pattern = rxSrc;
      rv.flags = typeof rxFlg === 'string' ? rxFlg : '';
      ro.value = rv;
      if (isRoot && ownership === 'root') ro.handle = __allocHandle(x, bucket);
      return ro;
    }
    var abLen = undefined;
    if (_ABLenGet) { try { abLen = _FnCall.call(_ABLenGet, x); } catch (e) { abLen = undefined; } }
    if (typeof abLen === 'number') {
      var abo = mkObj();
      abo.type = 'arraybuffer';
      if (isRoot && ownership === 'root') abo.handle = __allocHandle(x, bucket);
      return abo;
    }
    if (_ABIsView && _ABIsView(x)) {
      var tao = mkObj();
      tao.type = 'typedarray';
      if (isRoot && ownership === 'root') tao.handle = __allocHandle(x, bucket);
      return tao;
    }

    // Containers that participate in `internalId` and `maxDepth`.
    var dup = checkDup(x);
    if (dup) {
      if (isRoot && ownership === 'root') dup.handle = __allocHandle(x, bucket);
      return dup;
    }

    if (_AIsArr(x)) {
      var ao = mkObj();
      ao.type = 'array';
      if (isRoot && ownership === 'root') ao.handle = __allocHandle(x, bucket);
      regKnown(x, ao);
      if (depth > 0) {
        var arr = [];
        var len = x.length;
        for (var i = 0; i < len; i++) {
          var iv;
          try { iv = x[i]; } catch (e) { iv = undefined; }
          arr[arr.length] = ser(iv, depth - 1, false);
        }
        ao.value = arr;
      }
      return ao;
    }
    if (tag === '[object NodeList]') {
      var nlo = mkObj();
      nlo.type = 'nodelist';
      if (isRoot && ownership === 'root') nlo.handle = __allocHandle(x, bucket);
      regKnown(x, nlo);
      if (depth > 0) {
        var nl = [];
        var nlen = _gNlLen ? _safeCall(_gNlLen, x) : x.length;
        if (typeof nlen !== 'number') nlen = x.length | 0;
        for (var ni = 0; ni < nlen; ni++) nl[nl.length] = ser(x[ni], depth - 1, false);
        nlo.value = nl;
      }
      return nlo;
    }
    if (tag === '[object HTMLCollection]') {
      var hco = mkObj();
      hco.type = 'htmlcollection';
      if (isRoot && ownership === 'root') hco.handle = __allocHandle(x, bucket);
      regKnown(x, hco);
      if (depth > 0) {
        var hc = [];
        var hlen = _gHcLen ? _safeCall(_gHcLen, x) : x.length;
        if (typeof hlen !== 'number') hlen = x.length | 0;
        for (var hi = 0; hi < hlen; hi++) hc[hc.length] = ser(x[hi], depth - 1, false);
        hco.value = hc;
      }
      return hco;
    }
    var mapSize = undefined;
    if (_MapSizeGet) { try { mapSize = _FnCall.call(_MapSizeGet, x); } catch (e) { mapSize = undefined; } }
    if (typeof mapSize === 'number') {
      var mo = mkObj();
      mo.type = 'map';
      if (isRoot && ownership === 'root') mo.handle = __allocHandle(x, bucket);
      regKnown(x, mo);
      if (depth > 0) {
        var me = [];
        _FnCall.call(_MapForEach, x, function(mv, mk) {
          var sk = (typeof mk === 'string') ? mk : ser(mk, depth - 1, false);
          me[me.length] = [sk, ser(mv, depth - 1, false)];
        });
        mo.value = me;
      }
      return mo;
    }
    var setSize = undefined;
    if (_SetSizeGet) { try { setSize = _FnCall.call(_SetSizeGet, x); } catch (e) { setSize = undefined; } }
    if (typeof setSize === 'number') {
      var seto = mkObj();
      seto.type = 'set';
      if (isRoot && ownership === 'root') seto.handle = __allocHandle(x, bucket);
      regKnown(x, seto);
      if (depth > 0) {
        var se = [];
        _FnCall.call(_SetForEach, x, function(sv) { se[se.length] = ser(sv, depth - 1, false); });
        seto.value = se;
      }
      return seto;
    }

    // Non-Node WebIDL platform objects serialize as `{ type: "object" }` WITHOUT `value`.
    if (_PLATFORM_TAGS[tag] || matchFrameLocation(x)) {
      var plo = mkObj();
      plo.type = 'object';
      if (isRoot && ownership === 'root') plo.handle = __allocHandle(x, bucket);
      return plo;
    }

    // Plain JS object.
    var oo = mkObj();
    oo.type = 'object';
    if (isRoot && ownership === 'root') oo.handle = __allocHandle(x, bucket);
    regKnown(x, oo);
    if (depth > 0) {
      var pairs = [];
      var keys = [];
      try { keys = _OKeys(x); } catch (e) { keys = []; }
      for (var ki = 0; ki < keys.length; ki++) {
        var k = keys[ki];
        var kv;
        try { kv = x[k]; } catch (e) { kv = undefined; }
        pairs[pairs.length] = [k, ser(kv, depth - 1, false)];
      }
      oo.value = pairs;
    }
    return oo;
  }

  return ser(v, maxDepth, true);
}
__wd.__bidiSer = __ser;

// ---- Structured BiDi console + uncaught error bridge ----
var _origConLog = (typeof console === 'object' && console && typeof console.log === 'function')
  ? console.log.bind(console) : null;
var _LOG_PFX = '\x01__diting_bidi_log__:';
var _conWrapped = new _WSet();

function _fmtConsoleArg(a) {
  if (a === undefined) return 'undefined';
  if (a === null) return 'null';
  var t = typeof a;
  if (t === 'string') return a;
  if (t === 'boolean' || t === 'number') return '' + a;
  if (t === 'bigint') return _FnCall.call(_BigIntToStr, a);
  if (t === 'symbol') return _FnCall.call(_SymToStr, a);
  if (t === 'function') { try { return '' + a; } catch (e) { return 'function() {}'; } }
  if (_AIsArr(a)) return 'Array(' + a.length + ')';
  var tg = '';
  try { tg = _FnCall.call(_OToStr, a); } catch (e) {}
  if (tg === '[object Error]' || tg === '[object DOMException]'
      || _protoHas(a, _ErrorProto) || _protoHas(a, _DomExcProto)) {
    var en = '', em = '';
    try { en = a.name ? ('' + a.name) : 'Error'; } catch (e) { en = 'Error'; }
    try { em = a.message ? ('' + a.message) : ''; } catch (e) { em = ''; }
    return em ? (en + ': ' + em) : en;
  }
  var ms = undefined;
  if (_MapSizeGet) { try { ms = _FnCall.call(_MapSizeGet, a); } catch (e) {} }
  if (typeof ms === 'number') return 'Map(' + ms + ')';
  var ss = undefined;
  if (_SetSizeGet) { try { ss = _FnCall.call(_SetSizeGet, a); } catch (e) {} }
  if (typeof ss === 'number') return 'Set(' + ss + ')';
  try { return 'Object(' + _OKeys(a).length + ')'; } catch (e) { return '[object Object]'; }
}

function _parseStack(stackStr, skipCount) {
  var frames = [];
  if (typeof stackStr !== 'string' || !stackStr) return frames;
  var lines = _FnCall.call(_StrSplit, stackStr, '\n');
  var skipped = 0;
  var needSkip = skipCount | 0;
  var href = '';
  try { href = globalThis.location ? ('' + globalThis.location.href) : ''; } catch (e) {}
  for (var i = 1; i < lines.length; i++) {
    var ln = _FnCall.call(_StrTrim, lines[i]);
    if (_FnCall.call(_StrIndexOf, ln, 'at ') !== 0) continue;
    var body = _FnCall.call(_StrSlice, ln, 3);
    if (skipped < needSkip) { skipped++; continue; }
    var fnName = '';
    var loc = body;
    var lp = _FnCall.call(_StrIndexOf, body, ' (');
    if (lp !== -1 && _FnCall.call(_StrCharCodeAt, body, body.length - 1) === 41) {
      fnName = _FnCall.call(_StrSlice, body, 0, lp);
      loc = _FnCall.call(_StrSlice, body, lp + 2, body.length - 1);
    }
    var lastC = _FnCall.call(_StrLastIndexOf, loc, ':');
    if (lastC === -1) continue;
    var col = _ParseInt(_FnCall.call(_StrSlice, loc, lastC + 1), 10);
    var beforeC = _FnCall.call(_StrSlice, loc, 0, lastC);
    var prevC = _FnCall.call(_StrLastIndexOf, beforeC, ':');
    if (prevC === -1) continue;
    var line = _ParseInt(_FnCall.call(_StrSlice, beforeC, prevC + 1), 10);
    var url = _FnCall.call(_StrSlice, beforeC, 0, prevC);
    if (url === '<anonymous>' || url === '<eval-script>' || url === '<script>') url = '';
    else if (href && _FnCall.call(_StrIndexOf, url, 'inline-') === 0) url = href;
    else {
      var _hIdx = _FnCall.call(_StrLastIndexOf, url, '#inline-');
      if (_hIdx !== -1) {
        var _sfx = _FnCall.call(_StrSlice, url, _hIdx + 8);
        var _allD = _sfx.length > 0;
        for (var _di = 0; _di < _sfx.length; _di++) {
          var _dc = _FnCall.call(_StrCharCodeAt, _sfx, _di);
          if (_dc < 48 || _dc > 57) { _allD = false; break; }
        }
        if (_allD) url = _FnCall.call(_StrSlice, url, 0, _hIdx);
      }
    }
    if (fnName === '<anonymous>') fnName = '';
    var fr = _OCreate(null);
    fr.columnNumber = _NumIsNaN(col) ? 0 : _MathMax(0, col - 1);
    fr.functionName = fnName;
    fr.lineNumber = _NumIsNaN(line) ? 0 : _MathMax(0, line - 1);
    fr.url = url;
    frames[frames.length] = fr;
  }
  return frames;
}

function _emitBidiLog(payload) {
  if (!_origConLog) return;
  var s = __toJson(payload);
  if (s.length > 3800 && payload.args && payload.args.length) {
    var slim = _OCreate(null);
    slim.type = payload.type;
    slim.level = payload.level;
    slim.method = payload.method;
    slim.text = payload.text;
    slim.args = [];
    for (var i = 0; i < payload.args.length; i++) {
      var a0 = payload.args[i];
      var a1 = _OCreate(null);
      a1.type = a0.type;
      if (a0.sharedId !== undefined) a1.sharedId = a0.sharedId;
      if (a0.type === 'string' || a0.type === 'number' || a0.type === 'boolean' || a0.type === 'bigint' || a0.type === 'date' || a0.type === 'regexp') {
        a1.value = a0.value;
      }
      slim.args[slim.args.length] = a1;
    }
    slim.stackTrace = payload.stackTrace;
    s = __toJson(slim);
  }
  _origConLog(_LOG_PFX + s);
}

var _conFrameMap = new _WMap();
function __installConsoleOn(win, frameId) {
  if (!win || !win.console || typeof win.console !== 'object') return;
  var con = win.console;
  if (typeof frameId === 'string' && frameId) {
    try { _FnCall.call(_WMapSet, _conFrameMap, con, frameId); } catch (e) {}
  }
  if (_FnCall.call(_WSetHas, _conWrapped, con)) return;
  _FnCall.call(_WSetAdd, _conWrapped, con);
  if (win !== globalThis) _wrapProxyOn(win);
  function _curFid() {
    try { return _FnCall.call(_WMapGet, _conFrameMap, con) || ''; } catch (e) { return ''; }
  }
  var lastUncaught = null;
  if (typeof win.addEventListener === 'function') {
    try {
      win.addEventListener('error', function(ev) {
        if (!ev) return;
        if (ev.target && ev.target !== win) return;
        var errObj = ev.error;
        var hasErr = (errObj !== undefined && errObj !== null);
        var msg = hasErr ? _fmtConsoleArg(errObj)
          : (typeof ev.message === 'string' && ev.message ? ev.message : _fmtConsoleArg(errObj));
        var st = (errObj && typeof errObj.stack === 'string') ? _parseStack(errObj.stack, 0) : [];
        lastUncaught = { err: errObj, text: msg, ts: _PerfNow() };
        var je = _OCreate(null);
        je.type = 'javascript';
        je.level = 'error';
        je.text = msg;
        var fid = _curFid();
        if (fid) je.c = fid;
        var jst = _OCreate(null);
        jst.callFrames = st;
        je.stackTrace = jst;
        _emitBidiLog(je);
      }, true);
    } catch (e) {}
  }

  var timers = _OCreate(null);
  var counts = _OCreate(null);
  var serOpts = _OCreate(null);
  serOpts.maxDepth = 16;
  serOpts.maxDomDepth = 0;
  serOpts.includeShadowTree = 'none';
  serOpts.ownership = 'none';
  serOpts.contextId = '';

  function emitMethod(method, level, rawArgs, isUncaughtCheck) {
    if (isUncaughtCheck && lastUncaught && rawArgs.length === 1 && (_PerfNow() - lastUncaught.ts) < 50) {
      var lu = lastUncaught;
      if (rawArgs[0] === lu.err || rawArgs[0] === ('Uncaught ' + lu.text) || rawArgs[0] === lu.text) {
        lastUncaught = null;
        return;
      }
    }
    var stk = '';
    try { stk = (new _Error()).stack || ''; } catch (e) {}
    var textParts = [];
    var serArgs = [];
    for (var i = 0; i < rawArgs.length; i++) {
      var arg = rawArgs[i];
      if (i === 0 && typeof arg === 'string' && arg.length > 0 && _FnCall.call(_StrCharCodeAt, arg, 0) === 0) {
        if (_origConLog) _origConLog(arg);
        return;
      }
      textParts[textParts.length] = _fmtConsoleArg(arg);
      try { serArgs[serArgs.length] = __ser(arg, serOpts); } catch (e) {
        var fb = _OCreate(null); fb.type = 'undefined'; serArgs[serArgs.length] = fb;
      }
    }
    var txt = '';
    for (var ti = 0; ti < textParts.length; ti++) {
      if (ti > 0) txt += ' ';
      txt += textParts[ti];
    }
    var ev = _OCreate(null);
    ev.type = 'console';
    ev.level = level;
    ev.method = method;
    ev.text = txt;
    ev.args = serArgs;
    var fid = _curFid();
    if (fid) ev.c = fid;
    var stObj = _OCreate(null);
    stObj.callFrames = _parseStack(stk, 2);
    ev.stackTrace = stObj;
    _emitBidiLog(ev);
  }

  function emitText(method, level, txt, extraArgs) {
    var stk = '';
    try { stk = (new _Error()).stack || ''; } catch (e) {}
    var ev = _OCreate(null);
    ev.type = 'console';
    ev.level = level;
    ev.method = method;
    ev.text = txt;
    var fid2 = _curFid();
    if (fid2) ev.c = fid2;
    var sargs = [];
    var s0 = _OCreate(null); s0.type = 'string'; s0.value = txt;
    sargs[0] = s0;
    if (extraArgs) {
      for (var i = 0; i < extraArgs.length; i++) {
        try { sargs[sargs.length] = __ser(extraArgs[i], serOpts); } catch (e) {}
      }
    }
    ev.args = sargs;
    var stObj = _OCreate(null);
    stObj.callFrames = _parseStack(stk, 2);
    ev.stackTrace = stObj;
    _emitBidiLog(ev);
  }

  var simple = [
    ['log', 'info'], ['info', 'info'], ['debug', 'debug'],
    ['warn', 'warn'], ['error', 'error'], ['table', 'info'],
    ['trace', 'debug'], ['dir', 'info'], ['dirxml', 'info'],
    ['group', 'info'], ['groupCollapsed', 'info']
  ];
  for (var si = 0; si < simple.length; si++) {
    (function(m, lvl) {
      con[m] = function() {
        var arr = [];
        for (var j = 0; j < arguments.length; j++) arr[j] = arguments[j];
        emitMethod(m, lvl, arr, m === 'error');
      };
    })(simple[si][0], simple[si][1]);
  }
  con.assert = function(cond) {
    if (cond) return;
    var rest = [];
    for (var j = 1; j < arguments.length; j++) rest[rest.length] = arguments[j];
    emitMethod('assert', 'error', rest, false);
  };
  con.clear = function() {};
  con.groupEnd = function() { emitMethod('groupEnd', 'info', [], false); };
  con.count = function(label) {
    var lb = label === undefined ? 'default' : ('' + label);
    counts[lb] = (counts[lb] || 0) + 1;
    emitText('count', 'info', lb + ': ' + counts[lb], null);
  };
  con.countReset = function(label) {
    var lb = label === undefined ? 'default' : ('' + label);
    if (counts[lb] === undefined) {
      emitText('countReset', 'warn', "Count for '" + lb + "' does not exist", null);
    } else {
      delete counts[lb];
    }
  };
  con.time = function(label) {
    var lb = label === undefined ? 'default' : ('' + label);
    if (timers[lb] !== undefined) {
      emitText('time', 'warn', "Timer '" + lb + "' already exists", null);
    } else {
      timers[lb] = _PerfNow();
    }
  };
  con.timeLog = function(label) {
    var lb = label === undefined ? 'default' : ('' + label);
    if (timers[lb] === undefined) {
      emitText('timeLog', 'warn', "Timer '" + lb + "' does not exist", null);
      return;
    }
    var ms = _PerfNow() - timers[lb];
    var msg = lb + ': ' + ms + ' ms';
    var extras = [];
    for (var j = 1; j < arguments.length; j++) {
      msg += ' ' + _fmtConsoleArg(arguments[j]);
      extras[extras.length] = arguments[j];
    }
    emitText('timeLog', 'info', msg, extras);
  };
  con.timeEnd = function(label) {
    var lb = label === undefined ? 'default' : ('' + label);
    if (timers[lb] === undefined) {
      emitText('timeEnd', 'warn', "Timer '" + lb + "' does not exist", null);
      return;
    }
    var ms = _PerfNow() - timers[lb];
    delete timers[lb];
    emitText('timeEnd', 'info', lb + ': ' + ms + ' ms', null);
  };
}
__wd.__bidiInstallConsole = __installConsoleOn;
function _emitJsError(errObj) {
  var msg = _fmtConsoleArg(errObj);
  var st = (errObj && typeof errObj.stack === 'string') ? _parseStack(errObj.stack, 0) : [];
  var je = _OCreate(null);
  je.type = 'javascript';
  je.level = 'error';
  je.text = msg;
  var jst = _OCreate(null);
  jst.callFrames = st;
  je.stackTrace = jst;
  _emitBidiLog(je);
}
__wd.__bidiReportJsError = _emitJsError;
__installConsoleOn(globalThis);
if (__wd.__bidiPreBootErrQ && __wd.__bidiPreBootErrQ.length) {
  var __peq = __wd.__bidiPreBootErrQ;
  __wd.__bidiPreBootErrQ = null;
  for (var __pei = 0; __pei < __peq.length; __pei++) {
    try { _emitJsError(__peq[__pei]); } catch (e) {}
  }
}
if (__wd.__bidiPreBootChQ && __wd.__bidiPreBootChQ.length) {
  var __pq = __wd.__bidiPreBootChQ;
  __wd.__bidiPreBootChQ = null;
  for (var __si = 1; __si < __pq.length; __si++) {
    var __cur = __pq[__si];
    var __sj = __si - 1;
    while (__sj >= 0 && ((__pq[__sj].seq || 0) > (__cur.seq || 0)
      || ((__pq[__sj].seq || 0) === (__cur.seq || 0) && (__pq[__sj].ord || 0) > (__cur.ord || 0)))) {
      __pq[__sj + 1] = __pq[__sj];
      __sj--;
    }
    __pq[__sj + 1] = __cur;
  }
  var __msgs = [];
  for (var __qi = 0; __qi < __pq.length; __qi++) {
    var __it = __pq[__qi];
    try {
      var __qrv = __ser(__it.arg, __it.opts);
      var __qobj = _OCreate(null);
      __qobj.channel = __it.ch;
      __qobj.value = __qrv;
      if (__it.sb) __qobj.sandbox = __it.sb;
      __msgs[__msgs.length] = { emit: __it.emit, msg: '\x00__diting_bidi_ch__:' + __toJson(__qobj) };
    } catch (e) {}
  }
  var __href = '';
  try { __href = globalThis.location ? ('' + globalThis.location.href) : ''; } catch (e) {}
  if (__href === 'about:blank' && _OrigSetTimeout) {
    _OrigSetTimeout(function() {
      for (var __mi = 0; __mi < __msgs.length; __mi++) {
        try { __msgs[__mi].emit(__msgs[__mi].msg); } catch (e) {}
      }
    }, 20);
  } else {
    for (var __mi = 0; __mi < __msgs.length; __mi++) {
      try { __msgs[__mi].emit(__msgs[__mi].msg); } catch (e) {}
    }
  }
}
"#;

/// Assemble the full privileged document-start bootstrap script by appending
/// `dom_hooks_js::BIDI_DOM_HOOKS_BODY_JS` inside the pristine bootstrap IIFE.
pub(crate) fn bidi_bootstrap_script() -> String {
    let reg_ev = super::js_string_literal(super::bidi_preload_reg_event_name());
    let err_ev = super::js_string_literal(super::bidi_preload_err_event_name());
    format!(
        "{}\nvar _BIDI_PRELOAD_REG_EV = {};\nvar _BIDI_PRELOAD_ERR_EV = {};\n{}\n}})();",
        BIDI_BOOTSTRAP_JS_HEAD,
        reg_ev,
        err_ev,
        super::super::dom_hooks_js::BIDI_DOM_HOOKS_BODY_JS
    )
}

/// Compact JS serializer helper defining `__bidiSerialize(val, opts)`,
/// `__bidiSerializeJson(val, opts)`, `__bidiLookupShared(id)`,
/// `__bidiLookupHandle(id, bucket)`, and `__bidiAllocHandle(v, bucket)`
/// inside the calling scope. Delegates to the pristine document-start
/// bootstrap closure on `wdReg` whenever available.
pub(crate) const BIDI_SERIALIZE_HELPER_JS: &str = r#"
var __bidiC = globalThis.__diting_cdp;
var __bidiWd = (__bidiC && __bidiC.wdReg) || (__bidiC && (__bidiC.wdReg = { next: 1, map: Object.create(null), rev: new WeakMap() })) || { next: 1, map: Object.create(null), rev: new WeakMap() };
function __bidiHandles(bucket) {
  if (__bidiWd && typeof __bidiWd.__bidiGetRealmHandles === 'function') {
    return __bidiWd.__bidiGetRealmHandles(bucket || '__main__');
  }
  if (!(globalThis.__diting_bidi_handles instanceof Map)) {
    var m = new Map();
    m.__next = 1;
    try {
      Object.defineProperty(globalThis, '__diting_bidi_handles', { value: m, writable: true, enumerable: false, configurable: true });
    } catch (e) {
      globalThis.__diting_bidi_handles = m;
    }
  }
  return globalThis.__diting_bidi_handles;
}
function __bidiRegNode(el) {
  if (__bidiWd && typeof __bidiWd.__bidiRegNode === 'function') return __bidiWd.__bidiRegNode(el);
  if (!el || typeof el !== 'object') return null;
  var id = __bidiWd.rev.get(el);
  if (!id) {
    id = 'el-' + (__bidiWd.next++);
    __bidiWd.map[id] = el;
    __bidiWd.rev.set(el, id);
  }
  return id;
}
function __bidiLookupShared(id) {
  var el = __bidiWd.map[id] || null;
  if (el && el.isConnected === false) { delete __bidiWd.map[id]; return null; }
  return el;
}
function __bidiLookupHandle(id, bucket) {
  var m = __bidiHandles(bucket);
  var __B = __bidiWd && __bidiWd.__bidiBuiltins;
  var has = __B ? __B.MapHas.call(m, id) : m.has(id);
  return has ? { found: true, value: __B ? __B.MapGet.call(m, id) : m.get(id) } : { found: false, value: undefined };
}
function __bidiAllocHandle(v, bucket) {
  if (__bidiWd && typeof __bidiWd.__bidiAllocHandle === 'function') {
    return __bidiWd.__bidiAllocHandle(v, bucket || '__main__');
  }
  var m = __bidiHandles(bucket);
  var seq = m.__next || 1;
  m.__next = seq + 1;
  var id = 'bh-' + seq;
  m.set(id, v);
  return id;
}
function __bidiSerialize(v, opts) {
  if (__bidiWd && typeof __bidiWd.__bidiSer === 'function') {
    return __bidiWd.__bidiSer(v, opts);
  }
  if (v === undefined) return { type: 'undefined' };
  if (v === null) return { type: 'null' };
  var t = typeof v;
  if (t === 'boolean' || t === 'string' || t === 'number') return { type: t, value: v };
  return { type: 'object', value: [] };
}
function __bidiSerializeJson(v, opts) {
  var rv = __bidiSerialize(v, opts);
  if (__bidiWd && typeof __bidiWd.__bidiToJson === 'function') {
    return __bidiWd.__bidiToJson(rv);
  }
  return JSON.stringify(rv);
}
"#;
