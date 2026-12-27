//! W3C WebDriver BiDi `RemoteValue` serialization, `LocalValue` -> JS
//! conversion, and `ChannelValue` callback synthesis.
//!
//! DOM nodes registered during serialization reuse `globalThis.__diting_cdp.wdReg`
//! (`el-<N>`) so BiDi `sharedId`s are 100% interoperable with Classic WebDriver
//! element references (`element-6066-11e4-a52e-4f735466cecf`) and `input.performActions`.
//! Root handles (`ownership: "root"`) are stored in `globalThis.__diting_bidi_handles`
//! (`Map<string, any>`) so `script.disown` can release them in O(1).

use serde_json::Value;

use super::envelope::BidiError;

/// Sentinel console prefix emitted by BiDi channel functions and intercepted
/// by `bidi::push` to emit `script.message` events without leaking to `log.entryAdded`.
pub(crate) const BIDI_CHANNEL_PREFIX: &str = "\u{0}__diting_bidi_ch__:";

/// Privileged document-start bootstrap installed on every BiDi browsing context
/// (`PageOp::AddInitScript` with identifier `"__diting_bidi_bootstrap"`).
/// Ensures `globalThis.__diting_cdp.wdReg` and non-enumerable
/// `globalThis.__diting_bidi_handles` exist before any author script runs.
pub(crate) const BIDI_BOOTSTRAP_JS: &str = r#"(function(){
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
      value: __m,
      writable: true,
      enumerable: false,
      configurable: true
    });
  } catch (e) {
    globalThis.__diting_bidi_handles = __m;
  }
}
})();"#;

/// Pure-JS serializer helper defining `__bidiSerialize(val, opts)` and
/// `__bidiLookupShared(id)` / `__bidiLookupHandle(id)` inside the calling scope.
///
/// `opts`: `{ maxDepth?: number|null, maxDomDepth?: number|null, includeShadowTree?: "none"|"open"|"all", ownership?: "none"|"root", contextId?: string }`.
pub(crate) const BIDI_SERIALIZE_HELPER_JS: &str = r#"
var __bidiC = globalThis.__diting_cdp;
var __bidiWd = (__bidiC && __bidiC.wdReg) || (__bidiC && (__bidiC.wdReg = { next: 1, map: Object.create(null), rev: new WeakMap() })) || { next: 1, map: Object.create(null), rev: new WeakMap() };
function __bidiHandles() {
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
function __bidiLookupHandle(id) {
  var m = __bidiHandles();
  return m.has(id) ? { found: true, value: m.get(id) } : { found: false, value: undefined };
}
function __bidiAllocHandle(v) {
  var m = __bidiHandles();
  var seq = m.__next || 1;
  m.__next = seq + 1;
  var id = 'bh-' + seq;
  m.set(id, v);
  return id;
}
function __bidiSerialize(v, opts) {
  var o = opts || {};
  var maxDepth = (o.maxDepth === undefined || o.maxDepth === null) ? 64 : Math.max(0, Math.min(64, o.maxDepth | 0));
  var maxDomDepth = (o.maxDomDepth === undefined) ? 0 : (o.maxDomDepth === null ? 32 : Math.max(0, Math.min(32, o.maxDomDepth | 0)));
  var includeShadow = o.includeShadowTree || 'none';
  var ownership = o.ownership || 'none';
  var ctxId = o.contextId || '';
  var seen = new WeakSet();
  var tagOf = Object.prototype.toString;

  function serNode(n, domDepth, isRoot) {
    var out = { type: 'node' };
    var sid = __bidiRegNode(n);
    if (sid) out.sharedId = sid;
    if (isRoot && ownership === 'root') out.handle = __bidiAllocHandle(n);
    var nt = n.nodeType | 0;
    var nv = { nodeType: nt, childNodeCount: (n.childNodes && typeof n.childNodes.length === 'number') ? n.childNodes.length : 0 };
    if (nt === 1) {
      nv.localName = String(n.localName || (n.tagName || '').toLowerCase());
      nv.namespaceURI = n.namespaceURI || 'http://www.w3.org/1999/xhtml';
      var attrs = {};
      if (n.attributes) {
        for (var ai = 0; ai < n.attributes.length; ai++) {
          var a = n.attributes[ai];
          if (a && typeof a.name === 'string') attrs[a.name] = String(a.value || '');
        }
      }
      nv.attributes = attrs;
      if (includeShadow !== 'none' && n.shadowRoot) {
        var srMode = n.shadowRoot.mode || 'open';
        if (includeShadow === 'all' || srMode === 'open') {
          nv.shadowRoot = serNode(n.shadowRoot, domDepth > 0 ? domDepth - 1 : 0, false);
        }
      }
    } else if (nt === 3 || nt === 4 || nt === 7 || nt === 8) {
      nv.nodeValue = String(n.nodeValue == null ? '' : n.nodeValue);
    } else if (nt === 10) {
      nv.name = String(n.name || '');
      nv.publicId = String(n.publicId || '');
      nv.systemId = String(n.systemId || '');
    } else if (nt === 11 && typeof n.mode === 'string') {
      nv.mode = n.mode;
    }
    if (domDepth > 0 && n.childNodes && n.childNodes.length > 0 && !seen.has(n)) {
      seen.add(n);
      var kids = [];
      for (var ci = 0; ci < n.childNodes.length; ci++) {
        kids.push(serNode(n.childNodes[ci], domDepth - 1, false));
      }
      seen.delete(n);
      nv.children = kids;
    }
    out.value = nv;
    return out;
  }

  function ser(x, depth, isRoot) {
    if (x === undefined) return { type: 'undefined' };
    if (x === null) return { type: 'null' };
    var t = typeof x;
    if (t === 'boolean') return { type: 'boolean', value: x };
    if (t === 'string') return { type: 'string', value: x };
    if (t === 'bigint') return { type: 'bigint', value: x.toString() };
    if (t === 'number') {
      if (Number.isNaN(x)) return { type: 'number', value: 'NaN' };
      if (Object.is(x, -0)) return { type: 'number', value: '-0' };
      if (x === Infinity) return { type: 'number', value: 'Infinity' };
      if (x === -Infinity) return { type: 'number', value: '-Infinity' };
      return { type: 'number', value: x };
    }
    if (t === 'symbol') {
      var so = { type: 'symbol' };
      if (isRoot && ownership === 'root') so.handle = __bidiAllocHandle(x);
      return so;
    }
    if (t === 'function') {
      var fo = { type: 'function' };
      if (isRoot && ownership === 'root') fo.handle = __bidiAllocHandle(x);
      return fo;
    }
    var tag = '';
    try { tag = tagOf.call(x); } catch (e) { tag = '[object Object]'; }
    if (x === globalThis || tag === '[object Window]') {
      var wo = { type: 'window', value: { context: ctxId } };
      if (isRoot && ownership === 'root') wo.handle = __bidiAllocHandle(x);
      return wo;
    }
    var isNode = false;
    try { isNode = (typeof Node !== 'undefined' && x instanceof Node) || (typeof x.nodeType === 'number' && typeof x.nodeName === 'string'); } catch (e) {}
    if (isNode) return serNode(x, maxDomDepth, isRoot);
    if (x instanceof Promise || tag === '[object Promise]') {
      var po = { type: 'promise' };
      if (isRoot && ownership === 'root') po.handle = __bidiAllocHandle(x);
      return po;
    }
    if (x instanceof Error || tag === '[object Error]') {
      var eo = { type: 'error' };
      if (isRoot && ownership === 'root') eo.handle = __bidiAllocHandle(x);
      return eo;
    }
    if (x instanceof Date || tag === '[object Date]') {
      var dVal = isNaN(x.getTime()) ? 'Invalid Date' : x.toISOString();
      var do_ = { type: 'date', value: dVal };
      if (isRoot && ownership === 'root') do_.handle = __bidiAllocHandle(x);
      return do_;
    }
    if (x instanceof RegExp || tag === '[object RegExp]') {
      var ro = { type: 'regexp', value: { pattern: x.source, flags: x.flags } };
      if (isRoot && ownership === 'root') ro.handle = __bidiAllocHandle(x);
      return ro;
    }
    if (x instanceof ArrayBuffer || tag === '[object ArrayBuffer]') {
      var ab = { type: 'arraybuffer' };
      if (isRoot && ownership === 'root') ab.handle = __bidiAllocHandle(x);
      return ab;
    }
    if (typeof ArrayBuffer !== 'undefined' && ArrayBuffer.isView(x)) {
      var ta = { type: 'typedarray' };
      if (isRoot && ownership === 'root') ta.handle = __bidiAllocHandle(x);
      return ta;
    }
    if (Array.isArray(x)) {
      var ao = { type: 'array' };
      if (isRoot && ownership === 'root') ao.handle = __bidiAllocHandle(x);
      if (depth > 0 && !seen.has(x)) {
        seen.add(x);
        var arr = [];
        for (var i = 0; i < x.length; i++) {
          var iv;
          try { iv = x[i]; } catch (e) { iv = undefined; }
          arr.push(ser(iv, depth - 1, false));
        }
        seen.delete(x);
        ao.value = arr;
      }
      return ao;
    }
    if (tag === '[object NodeList]') {
      var nlo = { type: 'nodelist' };
      if (isRoot && ownership === 'root') nlo.handle = __bidiAllocHandle(x);
      if (depth > 0 && !seen.has(x)) {
        seen.add(x);
        var nl = [];
        for (var ni = 0; ni < x.length; ni++) nl.push(ser(x[ni], depth - 1, false));
        seen.delete(x);
        nlo.value = nl;
      }
      return nlo;
    }
    if (tag === '[object HTMLCollection]') {
      var hco = { type: 'htmlcollection' };
      if (isRoot && ownership === 'root') hco.handle = __bidiAllocHandle(x);
      if (depth > 0 && !seen.has(x)) {
        seen.add(x);
        var hc = [];
        for (var hi = 0; hi < x.length; hi++) hc.push(ser(x[hi], depth - 1, false));
        seen.delete(x);
        hco.value = hc;
      }
      return hco;
    }
    if (x instanceof Map || tag === '[object Map]') {
      var mo = { type: 'map' };
      if (isRoot && ownership === 'root') mo.handle = __bidiAllocHandle(x);
      if (depth > 0 && !seen.has(x)) {
        seen.add(x);
        var me = [];
        x.forEach(function(mv, mk) {
          var sk = (typeof mk === 'string') ? mk : ser(mk, depth - 1, false);
          me.push([sk, ser(mv, depth - 1, false)]);
        });
        seen.delete(x);
        mo.value = me;
      }
      return mo;
    }
    if (x instanceof Set || tag === '[object Set]') {
      var seto = { type: 'set' };
      if (isRoot && ownership === 'root') seto.handle = __bidiAllocHandle(x);
      if (depth > 0 && !seen.has(x)) {
        seen.add(x);
        var se = [];
        x.forEach(function(sv) { se.push(ser(sv, depth - 1, false)); });
        seen.delete(x);
        seto.value = se;
      }
      return seto;
    }
    var oo = { type: 'object' };
    if (isRoot && ownership === 'root') oo.handle = __bidiAllocHandle(x);
    if (depth > 0 && !seen.has(x)) {
      seen.add(x);
      var pairs = [];
      var keys = [];
      try { keys = Object.keys(x); } catch (e) {}
      for (var ki = 0; ki < keys.length; ki++) {
        var k = keys[ki];
        var kv;
        try { kv = x[k]; } catch (e) { kv = undefined; }
        pairs.push([k, ser(kv, depth - 1, false)]);
      }
      seen.delete(x);
      oo.value = pairs;
    }
    return oo;
  }
  return ser(v, maxDepth, true);
}
"#;

/// Metadata recorded when a `ChannelValue` appears in `LocalValue` arguments.
#[derive(Debug, Clone)]
#[allow(dead_code)] // Read by Wave 2 `script.rs` when constructing preload/call arguments.
pub(crate) struct BidiChannelBinding {
    pub channel: String,
    pub max_depth: Option<u64>,
    pub max_dom_depth: Option<u64>,
    pub include_shadow_tree: String,
    pub ownership: String,
}

const MAX_LOCAL_VALUE_DEPTH: usize = 64;

fn js_string_literal(s: &str) -> String {
    let raw = serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string());
    // Escape U+2028 / U+2029 so JS string literals are always valid in ES scripts.
    raw.replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Build a JS expression producing a W3C BiDi channel function `function(arg)`
/// that serializes its first argument to a BiDi `RemoteValue` and emits
/// `\x00__diting_bidi_ch__:<json>` so `push.rs` delivers `script.message`.
#[allow(dead_code)] // Called by Wave 2 `script.rs` and `local_value_to_js_expr`.
pub(crate) fn channel_value_to_js_fn(
    channel_id: &str,
    max_depth: Option<u64>,
    ownership: &str,
) -> String {
    channel_value_to_js_fn_opts(channel_id, max_depth, Some(0), "none", ownership)
}

/// Full-option variant of [`channel_value_to_js_fn`] supporting `maxDomDepth`
/// and `includeShadowTree`.
pub(crate) fn channel_value_to_js_fn_opts(
    channel_id: &str,
    max_depth: Option<u64>,
    max_dom_depth: Option<u64>,
    include_shadow_tree: &str,
    ownership: &str,
) -> String {
    let ch_lit = js_string_literal(channel_id);
    let max_depth_js = match max_depth {
        Some(n) => n.min(64).to_string(),
        None => "null".to_string(),
    };
    let max_dom_js = match max_dom_depth {
        Some(n) => n.min(32).to_string(),
        None => "null".to_string(),
    };
    let shadow_lit = js_string_literal(include_shadow_tree);
    let own_lit = js_string_literal(ownership);
    let prefix_lit = js_string_literal(BIDI_CHANNEL_PREFIX);
    format!(
        "(function(){{\
            {BIDI_SERIALIZE_HELPER_JS}\
            var __emit = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.mintEventEmitter === 'function')\
                ? globalThis.__diting_cdp.mintEventEmitter()\
                : (globalThis.__diting_cdp && globalThis.__diting_cdp.wdReg && globalThis.__diting_cdp.wdReg.__bidiEmit)\
                    ? globalThis.__diting_cdp.wdReg.__bidiEmit\
                    : function(m){{ if (typeof console === 'object' && console && typeof console.debug === 'function') console.debug(m); }};\
            var __opts = {{ maxDepth: {max_depth_js}, maxDomDepth: {max_dom_js}, includeShadowTree: {shadow_lit}, ownership: {own_lit} }};\
            return function(arg){{\
                var rv = __bidiSerialize(arg, __opts);\
                __emit({prefix_lit} + JSON.stringify({{ channel: {ch_lit}, value: rv }}));\
            }};\
        }})()"
    )
}

/// Convert a W3C BiDi `LocalValue` or `RemoteReference` JSON value into a safe
/// JavaScript expression evaluated inside the target realm.
#[allow(dead_code)] // Consumed by Wave 2 `script.rs` (`script.callFunction`, `script.addPreloadScript`).
pub(crate) fn local_value_to_js_expr(
    val: &Value,
    channels_out: &mut Vec<BidiChannelBinding>,
) -> Result<String, BidiError> {
    local_value_inner(val, channels_out, 0)
}

fn local_value_inner(
    val: &Value,
    channels_out: &mut Vec<BidiChannelBinding>,
    depth: usize,
) -> Result<String, BidiError> {
    if depth > MAX_LOCAL_VALUE_DEPTH {
        return Err(BidiError::invalid_argument(
            "LocalValue nesting depth exceeds maximum",
        ));
    }
    let Some(obj) = val.as_object() else {
        return Err(BidiError::invalid_argument(
            "LocalValue must be a JSON object",
        ));
    };

    // RemoteReference: `sharedId` takes precedence over `handle` per W3C BiDi.
    if let Some(shared_id) = obj.get("sharedId") {
        let Some(sid) = shared_id.as_str() else {
            return Err(BidiError::invalid_argument("sharedId must be a string"));
        };
        let sid_lit = js_string_literal(sid);
        return Ok(format!(
            "(function(){{ var __c = globalThis.__diting_cdp; var __w = __c && __c.wdReg; var __el = __w && __w.map[{sid_lit}]; if (!__el || __el.isConnected === false) throw new Error('__DITING_BIDI_NO_SUCH_NODE__'); return __el; }})()"
        ));
    }
    if let Some(handle_val) = obj.get("handle") {
        let Some(hid) = handle_val.as_str() else {
            return Err(BidiError::invalid_argument("handle must be a string"));
        };
        let hid_lit = js_string_literal(hid);
        return Ok(format!(
            "(function(){{ var __m = globalThis.__diting_bidi_handles; if (!(__m instanceof Map) || !__m.has({hid_lit})) throw new Error('__DITING_BIDI_NO_SUCH_HANDLE__'); return __m.get({hid_lit}); }})()"
        ));
    }

    let Some(kind) = obj.get("type").and_then(Value::as_str) else {
        return Err(BidiError::invalid_argument(
            "LocalValue missing string 'type' property",
        ));
    };

    match kind {
        "undefined" => Ok("undefined".to_string()),
        "null" => Ok("null".to_string()),
        "boolean" => {
            let b = obj
                .get("value")
                .and_then(Value::as_bool)
                .ok_or_else(|| BidiError::invalid_argument("boolean LocalValue requires bool"))?;
            Ok(if b { "true" } else { "false" }.to_string())
        }
        "string" => {
            let s = obj
                .get("value")
                .and_then(Value::as_str)
                .ok_or_else(|| BidiError::invalid_argument("string LocalValue requires string"))?;
            Ok(js_string_literal(s))
        }
        "number" => {
            let v = obj
                .get("value")
                .ok_or_else(|| BidiError::invalid_argument("number LocalValue missing value"))?;
            if let Some(s) = v.as_str() {
                match s {
                    "NaN" => Ok("NaN".to_string()),
                    "-0" => Ok("(-0)".to_string()),
                    "Infinity" => Ok("Infinity".to_string()),
                    "-Infinity" => Ok("(-Infinity)".to_string()),
                    _ => Err(BidiError::invalid_argument(format!(
                        "invalid special number value: {s}"
                    ))),
                }
            } else if let Some(n) = v.as_f64() {
                if !n.is_finite() {
                    return Err(BidiError::invalid_argument("non-finite JSON number"));
                }
                Ok(v.to_string())
            } else {
                Err(BidiError::invalid_argument(
                    "number LocalValue requires number or special number string",
                ))
            }
        }
        "bigint" => {
            let s = obj
                .get("value")
                .and_then(Value::as_str)
                .ok_or_else(|| BidiError::invalid_argument("bigint LocalValue requires string"))?;
            let digits = s.strip_prefix('-').unwrap_or(s);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(BidiError::invalid_argument(format!(
                    "invalid bigint value: {s}"
                )));
            }
            Ok(format!("BigInt({})", js_string_literal(s)))
        }
        "date" => {
            let s = obj.get("value").and_then(Value::as_str).ok_or_else(|| {
                BidiError::invalid_argument("date LocalValue requires ISO string")
            })?;
            Ok(format!("new Date({})", js_string_literal(s)))
        }
        "regexp" => {
            let v = obj
                .get("value")
                .and_then(Value::as_object)
                .ok_or_else(|| BidiError::invalid_argument("regexp LocalValue requires object"))?;
            let pattern = v
                .get("pattern")
                .and_then(Value::as_str)
                .ok_or_else(|| BidiError::invalid_argument("regexp requires string pattern"))?;
            let flags = match v.get("flags") {
                None | Some(Value::Null) => "",
                Some(f) => f
                    .as_str()
                    .ok_or_else(|| BidiError::invalid_argument("regexp flags must be string"))?,
            };
            Ok(format!(
                "new RegExp({}, {})",
                js_string_literal(pattern),
                js_string_literal(flags)
            ))
        }
        "array" => {
            let items = obj
                .get("value")
                .and_then(Value::as_array)
                .ok_or_else(|| BidiError::invalid_argument("array LocalValue requires array"))?;
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                parts.push(local_value_inner(item, channels_out, depth + 1)?);
            }
            Ok(format!("[{}]", parts.join(",")))
        }
        "set" => {
            let items = obj
                .get("value")
                .and_then(Value::as_array)
                .ok_or_else(|| BidiError::invalid_argument("set LocalValue requires array"))?;
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                parts.push(local_value_inner(item, channels_out, depth + 1)?);
            }
            Ok(format!("new Set([{}])", parts.join(",")))
        }
        "map" => {
            let entries = obj
                .get("value")
                .and_then(Value::as_array)
                .ok_or_else(|| BidiError::invalid_argument("map LocalValue requires array"))?;
            let mut pairs = Vec::with_capacity(entries.len());
            for entry in entries {
                let Some(pair) = entry.as_array().filter(|a| a.len() == 2) else {
                    return Err(BidiError::invalid_argument(
                        "map entry must be a [key, value] 2-element array",
                    ));
                };
                let k_expr = match &pair[0] {
                    Value::String(s) => js_string_literal(s),
                    other => local_value_inner(other, channels_out, depth + 1)?,
                };
                let v_expr = local_value_inner(&pair[1], channels_out, depth + 1)?;
                pairs.push(format!("[{k_expr},{v_expr}]"));
            }
            Ok(format!("new Map([{}])", pairs.join(",")))
        }
        "object" => {
            let entries = obj
                .get("value")
                .and_then(Value::as_array)
                .ok_or_else(|| BidiError::invalid_argument("object LocalValue requires array"))?;
            let mut stmts = String::from("(function(){var __o={};");
            for entry in entries {
                let Some(pair) = entry.as_array().filter(|a| a.len() == 2) else {
                    return Err(BidiError::invalid_argument(
                        "object entry must be a [key, value] 2-element array",
                    ));
                };
                let k_expr = match &pair[0] {
                    Value::String(s) => js_string_literal(s),
                    other => local_value_inner(other, channels_out, depth + 1)?,
                };
                let v_expr = local_value_inner(&pair[1], channels_out, depth + 1)?;
                stmts.push_str(&format!(
                    "Object.defineProperty(__o,{k_expr},{{value:{v_expr},enumerable:true,writable:true,configurable:true}});"
                ));
            }
            stmts.push_str("return __o;})()");
            Ok(stmts)
        }
        "channel" => {
            let v = obj
                .get("value")
                .and_then(Value::as_object)
                .ok_or_else(|| BidiError::invalid_argument("channel LocalValue requires object"))?;
            let channel = v
                .get("channel")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    BidiError::invalid_argument("channel requires non-empty string 'channel'")
                })?
                .to_string();
            let ser_opts = v.get("serializationOptions").and_then(Value::as_object);
            let max_depth = ser_opts
                .and_then(|o| o.get("maxObjectDepth"))
                .and_then(|m| match m {
                    Value::Null => Some(None),
                    Value::Number(n) => n.as_u64().map(Some),
                    _ => None,
                })
                .unwrap_or(None);
            let max_dom_depth = ser_opts
                .and_then(|o| o.get("maxDomDepth"))
                .and_then(|m| match m {
                    Value::Null => Some(None),
                    Value::Number(n) => n.as_u64().map(Some),
                    _ => None,
                })
                .unwrap_or(Some(0));
            let include_shadow_tree = ser_opts
                .and_then(|o| o.get("includeShadowTree"))
                .and_then(Value::as_str)
                .unwrap_or("none")
                .to_string();
            if !matches!(include_shadow_tree.as_str(), "none" | "open" | "all") {
                return Err(BidiError::invalid_argument(
                    "includeShadowTree must be 'none', 'open', or 'all'",
                ));
            }
            let ownership = v
                .get("ownership")
                .and_then(Value::as_str)
                .unwrap_or("none")
                .to_string();
            if !matches!(ownership.as_str(), "none" | "root") {
                return Err(BidiError::invalid_argument(
                    "ownership must be 'none' or 'root'",
                ));
            }
            let fn_js = channel_value_to_js_fn_opts(
                &channel,
                max_depth,
                max_dom_depth,
                &include_shadow_tree,
                &ownership,
            );
            channels_out.push(BidiChannelBinding {
                channel,
                max_depth,
                max_dom_depth,
                include_shadow_tree,
                ownership,
            });
            Ok(fn_js)
        }
        other => Err(BidiError::invalid_argument(format!(
            "unsupported LocalValue type: {other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn local_value_primitives_collections_and_channels() {
        let mut chs = Vec::new();
        assert_eq!(
            local_value_to_js_expr(&json!({"type": "undefined"}), &mut chs).unwrap(),
            "undefined"
        );
        assert_eq!(
            local_value_to_js_expr(&json!({"type": "null"}), &mut chs).unwrap(),
            "null"
        );
        assert_eq!(
            local_value_to_js_expr(&json!({"type": "number", "value": "-0"}), &mut chs).unwrap(),
            "(-0)"
        );
        assert_eq!(
            local_value_to_js_expr(&json!({"type": "number", "value": "NaN"}), &mut chs).unwrap(),
            "NaN"
        );
        assert_eq!(
            local_value_to_js_expr(
                &json!({"type": "bigint", "value": "-9007199254740993"}),
                &mut chs
            )
            .unwrap(),
            r#"BigInt("-9007199254740993")"#
        );
        assert!(
            local_value_to_js_expr(&json!({"type": "bigint", "value": "1;alert(1)"}), &mut chs)
                .is_err()
        );
        let obj_js = local_value_to_js_expr(
            &json!({"type": "object", "value": [["__proto__", {"type": "number", "value": 42}]]}),
            &mut chs,
        )
        .unwrap();
        assert!(obj_js.contains("Object.defineProperty"));
        let ch_js = local_value_to_js_expr(
            &json!({"type": "channel", "value": {"channel": "c1", "ownership": "root"}}),
            &mut chs,
        )
        .unwrap();
        assert!(ch_js.contains("__diting_bidi_ch__:"));
        assert_eq!(chs.len(), 1);
        assert_eq!(chs[0].channel, "c1");
        assert_eq!(chs[0].ownership, "root");
    }
}
