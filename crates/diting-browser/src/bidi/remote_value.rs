//! W3C WebDriver BiDi `RemoteValue` serialization, `LocalValue` -> JS
//! conversion, `ChannelValue` callback synthesis, and document-start bootstrap.
//!
//! DOM nodes registered during serialization reuse `globalThis.__diting_cdp.wdReg`
//! (`el-<N>`) keyed by backend node id when available so BiDi `sharedId`s are
//! interoperable across sandboxes, Classic WebDriver, and `input.performActions`.
//! Root handles (`ownership: "root"`) are scoped per realm bucket inside
//! `globalThis.__diting_cdp.wdReg.__bidiHandleMaps` so `script.disown` in one
//! realm/sandbox never releases handles owned by another realm.

#[path = "remote_value_js.rs"]
mod remote_value_js;

use std::sync::LazyLock;

use serde_json::{Map, Value};

use super::envelope::BidiError;
pub(crate) use remote_value_js::{BIDI_SERIALIZE_HELPER_JS, bidi_bootstrap_script};

/// Per-process secret CustomEvent name allowing unprivileged document-start
/// BiDi preload scripts to register metadata for child iframes and popups
/// without touching `globalThis.__diting_cdp` or exposing any global symbol.
pub(crate) fn bidi_preload_reg_event_name() -> &'static str {
    static TOKEN: LazyLock<String> =
        LazyLock::new(|| format!("__diting_bidi_reg_{}", uuid::Uuid::new_v4().simple()));
    TOKEN.as_str()
}

/// Per-process secret CustomEvent / Symbol.for name allowing unprivileged
/// preload scripts to report uncaught errors as `log.JavascriptLogEntry`
/// events even if they execute before bootstrap.
pub(crate) fn bidi_preload_err_event_name() -> &'static str {
    static TOKEN: LazyLock<String> =
        LazyLock::new(|| format!("__diting_bidi_err_{}", uuid::Uuid::new_v4().simple()));
    TOKEN.as_str()
}

/// Sentinel console prefix emitted by BiDi channel functions and intercepted
/// by `bidi::push` / `bidi::script` to emit `script.message` events.
pub(crate) const BIDI_CHANNEL_PREFIX: &str = "\u{0}__diting_bidi_ch__:";

/// Internal sentinel console prefix emitted by BiDi document-start DOM hooks
/// (`historyUpdated`, `fragmentNavigated`, popups, etc.) and consumed by
/// `bidi::log`, `bidi::lifecycle`, and `bidi::push`.
pub(crate) const BIDI_EV_PREFIX: &str = "\u{0}__diting_bidi_ev__:";

/// Non-NUL console envelope prefix emitted by the BiDi document-start console
/// wrapper and decoded by `bidi::log::console_event_to_log_entry*` into full
/// structured `ConsoleLogEntry` / `JavascriptLogEntry` payloads.
pub(crate) const BIDI_LOG_PREFIX: &str = "\u{1}__diting_bidi_log__:";

const MAX_SAFE_JS_UINT: u64 = 9_007_199_254_740_991;
const MAX_LOCAL_VALUE_DEPTH: usize = 64;

/// Metadata recorded when a `ChannelValue` appears in `LocalValue` arguments.
#[derive(Debug, Clone)]
#[allow(dead_code)] // Populated during LocalValue compilation; fields inspected by tests/diagnostics.
pub(crate) struct BidiChannelBinding {
    pub channel: String,
    pub max_depth: Option<u64>,
    pub max_dom_depth: Option<u64>,
    pub include_shadow_tree: String,
    pub ownership: String,
}

pub(super) fn js_string_literal(s: &str) -> String {
    serde_json::to_string(s)
        .unwrap_or_else(|_| "\"\"".to_string())
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Validate an ECMA-262 Date Time String Format string (W3C BiDi `DateLocalValue`).
///
/// Accepts `YYYY`, `YYYY-MM`, `YYYY-MM-DD`, with optional `THH:mm[:ss[.s+]][Z|±HH:mm]`
/// and expanded 6-digit signed years `±YYYYYY` (rejecting `-000000`, out-of-range
/// month/day/hour/minute/second/tz-offset, and `24:xx` with non-zero minutes/seconds).
pub(crate) fn is_valid_bidi_date_string(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    // Year: 4 digits OR (+|-) + 6 digits (not -000000).
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        let neg = b[i] == b'-';
        i += 1;
        if i + 6 > b.len() || !b[i..i + 6].iter().all(u8::is_ascii_digit) {
            return false;
        }
        if neg && &b[i..i + 6] == b"000000" {
            return false;
        }
        i += 6;
    } else {
        if i + 4 > b.len() || !b[i..i + 4].iter().all(u8::is_ascii_digit) {
            return false;
        }
        i += 4;
    }

    // Optional -MM and -DD.
    if i < b.len() && b[i] == b'-' {
        i += 1;
        let Some(mm) = parse_2d(b, i) else {
            return false;
        };
        if !(1..=12).contains(&mm) {
            return false;
        }
        i += 2;
        if i < b.len() && b[i] == b'-' {
            i += 1;
            let Some(dd) = parse_2d(b, i) else {
                return false;
            };
            if !(1..=31).contains(&dd) {
                return false;
            }
            i += 2;
        }
    }

    if i == b.len() {
        return true;
    }
    if b[i] != b'T' {
        return false;
    }
    i += 1;

    // Time: HH:mm[:ss[.s+]]
    let Some(hh) = parse_2d(b, i) else {
        return false;
    };
    i += 2;
    if i >= b.len() || b[i] != b':' {
        return false;
    }
    i += 1;
    let Some(min) = parse_2d(b, i) else {
        return false;
    };
    i += 2;
    if min > 59 {
        return false;
    }
    let mut sec = 0u32;
    let mut frac_nonzero = false;
    if i < b.len() && b[i] == b':' {
        i += 1;
        let Some(ss) = parse_2d(b, i) else {
            return false;
        };
        if ss > 59 {
            return false;
        }
        sec = ss;
        i += 2;
        if i < b.len() && b[i] == b'.' {
            i += 1;
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                if b[i] != b'0' {
                    frac_nonzero = true;
                }
                i += 1;
            }
            if i == start {
                return false;
            }
        }
    }
    if hh > 24 || (hh == 24 && (min != 0 || sec != 0 || frac_nonzero)) {
        return false;
    }

    if i == b.len() {
        return true;
    }
    // Timezone: Z or (+|-)HH:mm (HH <= 23, mm <= 59).
    if b[i] == b'Z' {
        return i + 1 == b.len();
    }
    if b[i] == b'+' || b[i] == b'-' {
        i += 1;
        let Some(tzh) = parse_2d(b, i) else {
            return false;
        };
        i += 2;
        if tzh > 23 || i >= b.len() || b[i] != b':' {
            return false;
        }
        i += 1;
        let Some(tzm) = parse_2d(b, i) else {
            return false;
        };
        i += 2;
        return tzm <= 59 && i == b.len();
    }
    false
}

fn parse_2d(b: &[u8], i: usize) -> Option<u32> {
    if i + 2 > b.len() || !b[i].is_ascii_digit() || !b[i + 1].is_ascii_digit() {
        return None;
    }
    Some(u32::from(b[i] - b'0') * 10 + u32::from(b[i + 1] - b'0'))
}

fn parse_channel_depth(
    opts: &Map<String, Value>,
    key: &str,
    default: Option<u64>,
) -> Result<Option<u64>, BidiError> {
    match opts.get(key) {
        None => Ok(default),
        Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .filter(|&n| n <= MAX_SAFE_JS_UINT)
            .map(Some)
            .ok_or_else(|| {
                BidiError::invalid_argument(format!(
                    "channel serializationOptions.{key} must be a non-negative integer or null"
                ))
            }),
    }
}

/// Build a JS expression producing a W3C BiDi channel function `function(arg)`
/// that serializes its first argument to a BiDi `RemoteValue` (scoped to
/// `handle_bucket`) and emits `\x00__diting_bidi_ch__:<json>` so `push.rs` /
/// `script.rs` delivers `script.message`.
pub(crate) fn channel_value_to_js_fn_bucket(
    channel_id: &str,
    max_depth: Option<u64>,
    max_dom_depth: Option<u64>,
    include_shadow_tree: &str,
    ownership: &str,
    handle_bucket: &str,
) -> String {
    let ch_lit = js_string_literal(channel_id);
    let max_depth_js = match max_depth {
        Some(n) => n.min(512).to_string(),
        None => "null".to_string(),
    };
    let max_dom_js = match max_dom_depth {
        Some(n) => n.min(64).to_string(),
        None => "null".to_string(),
    };
    let shadow_lit = js_string_literal(include_shadow_tree);
    let own_lit = js_string_literal(ownership);
    let bucket_lit = js_string_literal(handle_bucket);
    let prefix_lit = js_string_literal(BIDI_CHANNEL_PREFIX);
    let sb_lit = js_string_literal(handle_bucket.strip_prefix("sb:").unwrap_or(""));
    format!(
        "(function(){{\
            var __c = globalThis.__diting_cdp;\
            var __wd = (__c && __c.wdReg) || (__c && (__c.wdReg = {{ next: 1, map: Object.create(null), rev: new WeakMap() }}));\
            var __emit = (__c && typeof __c.mintEventEmitter === 'function')\
                ? __c.mintEventEmitter()\
                : (__wd && __wd.__bidiEmit)\
                    ? __wd.__bidiEmit\
                    : function(m){{ if (typeof console === 'object' && console && typeof console.debug === 'function') console.debug(m); }};\
            var __opts = {{ maxDepth: {max_depth_js}, maxDomDepth: {max_dom_js}, includeShadowTree: {shadow_lit}, ownership: {own_lit}, handleBucket: {bucket_lit} }};\
            var __ch = {ch_lit};\
            var __sb = {sb_lit};\
            var __pfx = {prefix_lit};\
            return function(arg){{\
                if (__wd && !__wd.__bidiBooted) {{\
                    var q = __wd.__bidiPreBootChQ || (__wd.__bidiPreBootChQ = []);\
                    q[q.length] = {{ seq: __wd.__bidiCurPreloadSeq || 0, ord: q.length, ch: __ch, sb: __sb, arg: arg, opts: __opts, emit: __emit }};\
                    return;\
                }}\
                var ser = (__wd && typeof __wd.__bidiSer === 'function') ? __wd.__bidiSer : null;\
                var toJ = (__wd && typeof __wd.__bidiToJson === 'function') ? __wd.__bidiToJson : JSON.stringify;\
                var B = __wd && __wd.__bidiBuiltins;\
                var rv = ser ? ser(arg, __opts) : (arg === undefined ? {{ type: 'undefined' }} : arg === null ? {{ type: 'null' }} : {{ type: 'object', value: [] }});\
                var obj = B ? B.ObjectCreate(null) : {{}};\
                obj.channel = __ch;\
                obj.value = rv;\
                if (__sb) obj.sandbox = __sb;\
                __emit(__pfx + toJ(obj));\
            }};\
        }})()"
    )
}

/// Convert a W3C BiDi `LocalValue` or `RemoteReference` JSON value into a safe
/// JavaScript expression evaluated inside the main realm.
#[cfg(test)]
pub(crate) fn local_value_to_js_expr(
    val: &Value,
    channels_out: &mut Vec<BidiChannelBinding>,
) -> Result<String, BidiError> {
    local_value_inner(val, channels_out, None, "__main__", false, 0)
}

/// Realm-aware `LocalValue` -> JS compiler used by `script.rs`:
/// - Main world (`use_builtins = true`, `refs_out = None`): constructs `Map`,
///   `Set`, `Object`, `Date`, `RegExp`, `BigInt` via saved pristine `__B`
///   built-ins (immune to page prototype overrides / deleted globals).
/// - Sandbox / child iframe (`use_builtins = false`, `refs_out = Some(...)`):
///   hoists `sharedId`, `handle`, and `channel` leaves into `refs_out` (resolved
///   in main world first) and emits `__diting_r[i]`, so containers are created
///   with the target realm's own constructors (`arg instanceof Set === true`).
pub(crate) fn local_value_to_js_expr_for_realm(
    val: &Value,
    handle_bucket: &str,
    use_builtins: bool,
    refs_out: Option<&mut Vec<String>>,
    channels_out: &mut Vec<BidiChannelBinding>,
) -> Result<String, BidiError> {
    local_value_inner(val, channels_out, refs_out, handle_bucket, use_builtins, 0)
}

fn push_ref_or_inline(expr: String, refs_out: &mut Option<&mut Vec<String>>) -> String {
    if let Some(refs) = refs_out.as_deref_mut() {
        let idx = refs.len();
        refs.push(expr);
        format!("__diting_r[{idx}]")
    } else {
        expr
    }
}

fn local_value_inner(
    val: &Value,
    channels_out: &mut Vec<BidiChannelBinding>,
    mut refs_out: Option<&mut Vec<String>>,
    handle_bucket: &str,
    use_builtins: bool,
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
    // Note: disconnected nodes (Attr, DocumentFragment, ProcessingInstruction)
    // remain valid BiDi shared references within their document lifetime.
    if let Some(shared_id) = obj.get("sharedId") {
        let Some(sid) = shared_id.as_str() else {
            return Err(BidiError::invalid_argument("sharedId must be a string"));
        };
        let sid_lit = js_string_literal(sid);
        let expr = format!(
            "(function(){{ var __c = globalThis.__diting_cdp; var __w = __c && __c.wdReg; var __el = __w && __w.map[{sid_lit}]; if (!__el) throw new Error('__DITING_BIDI_NO_SUCH_NODE__'); return __el; }})()"
        );
        return Ok(push_ref_or_inline(expr, &mut refs_out));
    }
    if let Some(handle_val) = obj.get("handle") {
        let Some(hid) = handle_val.as_str() else {
            return Err(BidiError::invalid_argument("handle must be a string"));
        };
        let hid_lit = js_string_literal(hid);
        let bkt_lit = js_string_literal(handle_bucket);
        let expr = format!(
            "(function(){{ var __c = globalThis.__diting_cdp; var __w = __c && __c.wdReg; var __B = __w && __w.__bidiBuiltins; var __m = (__w && typeof __w.__bidiGetRealmHandles === 'function') ? __w.__bidiGetRealmHandles({bkt_lit}) : (__w && __w.__bidiHandleMaps && __w.__bidiHandleMaps[{bkt_lit}]); var __has = __m && (__B ? __B.MapHas.call(__m, {hid_lit}) : (__m instanceof Map && __m.has({hid_lit}))); if (!__has) throw new Error('__DITING_BIDI_NO_SUCH_HANDLE__'); return __B ? __B.MapGet.call(__m, {hid_lit}) : __m.get({hid_lit}); }})()"
        );
        return Ok(push_ref_or_inline(expr, &mut refs_out));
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
            let lit = js_string_literal(s);
            if use_builtins {
                Ok(format!("(__B ? __B.BigInt : BigInt)({lit})"))
            } else {
                Ok(format!("BigInt({lit})"))
            }
        }
        "date" => {
            let s = obj.get("value").and_then(Value::as_str).ok_or_else(|| {
                BidiError::invalid_argument("date LocalValue requires ISO string")
            })?;
            if !is_valid_bidi_date_string(s) {
                return Err(BidiError::invalid_argument(format!(
                    "invalid date LocalValue string: {s}"
                )));
            }
            let lit = js_string_literal(s);
            if use_builtins {
                Ok(format!("new (__B ? __B.Date : Date)({lit})"))
            } else {
                Ok(format!("new Date({lit})"))
            }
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
            let p_lit = js_string_literal(pattern);
            let f_lit = js_string_literal(flags);
            if use_builtins {
                Ok(format!("new (__B ? __B.RegExp : RegExp)({p_lit}, {f_lit})"))
            } else {
                Ok(format!("new RegExp({p_lit}, {f_lit})"))
            }
        }
        "array" => {
            let items = obj
                .get("value")
                .and_then(Value::as_array)
                .ok_or_else(|| BidiError::invalid_argument("array LocalValue requires array"))?;
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                parts.push(local_value_inner(
                    item,
                    channels_out,
                    refs_out.as_deref_mut(),
                    handle_bucket,
                    use_builtins,
                    depth + 1,
                )?);
            }
            Ok(format!("[{}]", parts.join(",")))
        }
        "set" => {
            let items = obj
                .get("value")
                .and_then(Value::as_array)
                .ok_or_else(|| BidiError::invalid_argument("set LocalValue requires array"))?;
            let mut stmts = if use_builtins {
                String::from(
                    "(function(){var __s=new (__B?__B.Set:Set)();var __a=__B?__B.SetAdd:Set.prototype.add;",
                )
            } else {
                String::from("(function(){var __s=new Set();var __a=Set.prototype.add;")
            };
            for item in items {
                let expr = local_value_inner(
                    item,
                    channels_out,
                    refs_out.as_deref_mut(),
                    handle_bucket,
                    use_builtins,
                    depth + 1,
                )?;
                stmts.push_str(&format!("__a.call(__s,{expr});"));
            }
            stmts.push_str("return __s;})()");
            Ok(stmts)
        }
        "map" => {
            let entries = obj
                .get("value")
                .and_then(Value::as_array)
                .ok_or_else(|| BidiError::invalid_argument("map LocalValue requires array"))?;
            let mut stmts = if use_builtins {
                String::from(
                    "(function(){var __m=new (__B?__B.Map:Map)();var __s=__B?__B.MapSet:Map.prototype.set;",
                )
            } else {
                String::from("(function(){var __m=new Map();var __s=Map.prototype.set;")
            };
            for entry in entries {
                let Some(pair) = entry.as_array().filter(|a| a.len() == 2) else {
                    return Err(BidiError::invalid_argument(
                        "map entry must be a [key, value] 2-element array",
                    ));
                };
                let k_expr = match &pair[0] {
                    Value::String(s) => js_string_literal(s),
                    other => local_value_inner(
                        other,
                        channels_out,
                        refs_out.as_deref_mut(),
                        handle_bucket,
                        use_builtins,
                        depth + 1,
                    )?,
                };
                let v_expr = local_value_inner(
                    &pair[1],
                    channels_out,
                    refs_out.as_deref_mut(),
                    handle_bucket,
                    use_builtins,
                    depth + 1,
                )?;
                stmts.push_str(&format!("__s.call(__m,{k_expr},{v_expr});"));
            }
            stmts.push_str("return __m;})()");
            Ok(stmts)
        }
        "object" => {
            let entries = obj
                .get("value")
                .and_then(Value::as_array)
                .ok_or_else(|| BidiError::invalid_argument("object LocalValue requires array"))?;
            let def_fn = if use_builtins {
                "(__B?__B.ObjectDefineProperty:Object.defineProperty)"
            } else {
                "Object.defineProperty"
            };
            let mut stmts = String::from("(function(){var __o={};");
            for entry in entries {
                let Some(pair) = entry.as_array().filter(|a| a.len() == 2) else {
                    return Err(BidiError::invalid_argument(
                        "object entry must be a [key, value] 2-element array",
                    ));
                };
                let k_expr = match &pair[0] {
                    Value::String(s) => js_string_literal(s),
                    other => local_value_inner(
                        other,
                        channels_out,
                        refs_out.as_deref_mut(),
                        handle_bucket,
                        use_builtins,
                        depth + 1,
                    )?,
                };
                let v_expr = local_value_inner(
                    &pair[1],
                    channels_out,
                    refs_out.as_deref_mut(),
                    handle_bucket,
                    use_builtins,
                    depth + 1,
                )?;
                stmts.push_str(&format!(
                    "{def_fn}(__o,{k_expr},{{value:{v_expr},enumerable:true,writable:true,configurable:true}});"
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
                .ok_or_else(|| BidiError::invalid_argument("channel requires string 'channel'"))?
                .to_string();
            let (mut max_depth, mut max_dom_depth, mut include_shadow_tree) =
                (None, Some(0), "none".to_string());
            if let Some(raw_so) = v.get("serializationOptions") {
                let so = raw_so.as_object().ok_or_else(|| {
                    BidiError::invalid_argument("channel serializationOptions must be an object")
                })?;
                max_depth = parse_channel_depth(so, "maxObjectDepth", None)?;
                max_dom_depth = parse_channel_depth(so, "maxDomDepth", Some(0))?;
                if let Some(ist) = so.get("includeShadowTree") {
                    let s = ist.as_str().ok_or_else(|| {
                        BidiError::invalid_argument(
                            "channel includeShadowTree must be 'none', 'open', or 'all'",
                        )
                    })?;
                    if !matches!(s, "none" | "open" | "all") {
                        return Err(BidiError::invalid_argument(
                            "channel includeShadowTree must be 'none', 'open', or 'all'",
                        ));
                    }
                    include_shadow_tree = s.to_string();
                }
            }
            let ownership = match v.get("ownership") {
                None => "none".to_string(),
                Some(ow) => {
                    let s = ow.as_str().ok_or_else(|| {
                        BidiError::invalid_argument("channel ownership must be 'none' or 'root'")
                    })?;
                    if !matches!(s, "none" | "root") {
                        return Err(BidiError::invalid_argument(
                            "channel ownership must be 'none' or 'root'",
                        ));
                    }
                    s.to_string()
                }
            };
            let fn_js = channel_value_to_js_fn_bucket(
                &channel,
                max_depth,
                max_dom_depth,
                &include_shadow_tree,
                &ownership,
                handle_bucket,
            );
            channels_out.push(BidiChannelBinding {
                channel,
                max_depth,
                max_dom_depth,
                include_shadow_tree,
                ownership,
            });
            Ok(push_ref_or_inline(fn_js, &mut refs_out))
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

    #[test]
    fn validates_bidi_date_strings_and_channel_options() {
        for good in [
            "2024",
            "2024-01",
            "2024-01-31",
            "2022-05-31T13:47:29.000Z",
            "+275760-09-13T00:00:00.001Z",
            "-271821-04-19T23:59:59.999Z",
            "2024-01-01T24:00:00.000Z",
            "2024-01-01T00:00+23:59",
        ] {
            assert!(is_valid_bidi_date_string(good), "should accept {good}");
        }
        for bad in [
            "January 1, 2024",
            "2024-13-01",
            "2024-01-32",
            "2024-01-01T25:00Z",
            "2024-01-01T00:60Z",
            "2024-01-01T00:00:60Z",
            "2024-01-01T00:00+25:00",
            "-000000-01-01",
            "2024-01-01T24:30Z",
            "2024-01-01T00:00+24:00",
        ] {
            assert!(!is_valid_bidi_date_string(bad), "should reject {bad}");
        }
        let mut chs = Vec::new();
        assert!(
            local_value_to_js_expr(
                &json!({"type": "channel", "value": {"channel": "c", "ownership": 42}}),
                &mut chs
            )
            .is_err()
        );
        assert!(
            local_value_to_js_expr(
                &json!({"type": "channel", "value": {"channel": "c", "serializationOptions": {"maxDomDepth": -1}}}),
                &mut chs
            )
            .is_err()
        );
    }
}
