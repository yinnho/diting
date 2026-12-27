//! W3C WebDriver BiDi `script` module:
//! - `script.evaluate`
//! - `script.callFunction`
//! - `script.getRealms`
//! - `script.addPreloadScript`
//! - `script.removePreloadScript`
//! - `script.disown`
//!
//! Security & realm invariants:
//! - Unprivileged user expressions and `functionDeclaration` NEVER see
//!   `globalThis.__diting_cdp`: main-world execution runs via unprivileged
//!   `EvalRemote` / `CallOn`, sandbox execution delegates to native
//!   `evalIsolatedWorld` / `callIsolatedWorld` (which drop privilege via
//!   `without_cdp_bridge_privileged` before compiling user code), and
//!   channel-bearing preload scripts drop privilege via `EventTarget` before
//!   evaluating the JSON-escaped `functionDeclaration`.
//! - `BidiHub` lock is NEVER held across `.await`.

use std::collections::HashMap;

use diting::diting_js::runtime::{EvalOutcome, ExceptionInfo, RemoteObjectInfo};
use serde_json::{Value, json};

use crate::session::{CallOnRequest, HandleParts, PageOp, SessionCommand, send_command};

use super::envelope::BidiError;
use super::hub::{self, BidiHub, BidiInitScript, BidiTargetRef};
use super::remote_value::{BIDI_SERIALIZE_HELPER_JS, BidiChannelBinding, local_value_to_js_expr};

const MAX_SAFE_JS_UINT: u64 = 9_007_199_254_740_991;
const MAX_CALL_ARGUMENTS: usize = 1024;
const MAX_PRELOAD_ARGUMENTS: usize = 256;
const MAX_DISOWN_HANDLES: usize = 4096;
const SERIALIZE_TIMEOUT_MS: u64 = 15_000;

/// Lazy isolated-world prototype proxy installer for BiDi sandboxes when CDP's
/// `POPUP_HOOK_JS` is not mounted on the tab; hooks native `world_membrane`.
const ENSURE_ISO_PROTO_JS: &str = r#"if(__c&&typeof __c.getIsoProto!=='function'){var _O=Object,_gopd=_O.getOwnPropertyDescriptor,_gopn=_O.getOwnPropertyNames,_gpo=_O.getPrototypeOf,_cr=_O.create,_ho=_O.prototype.hasOwnProperty,_S=Set,_sA=_S.prototype.add,_sH=_S.prototype.has,_sE=_S.prototype.forEach,_P=Proxy,_rG=Reflect.get,_rD=Reflect.defineProperty,_rO=Reflect.ownKeys,_fS=Function.prototype.toString,_cl=Function.prototype.call.bind(Function.prototype.call),_bd=Function.prototype.call.bind(Function.prototype.bind),_b=new _S();var _aP=function(o){if(!o)return;var ks=_gopn(o);for(var i=0;i<ks.length;i++)if(ks[i].indexOf('__diting')!==0)_cl(_sA,_b,ks[i]);};if(typeof Window==='function')_aP(Window.prototype);if(typeof EventTarget==='function')_aP(EventTarget.prototype);var _gks=_gopn(globalThis);for(var _i=0;_i<_gks.length;_i++){var _k=_gks[_i];if(_k.indexOf('__diting')===0)continue;var _d=_gopd(globalThis,_k);if(!_d)continue;if(!_d.enumerable)_cl(_sA,_b,_k);else if(_d.get){try{if(_cl(_fS,_d.get).indexOf('[native code]')!==-1)_cl(_sA,_b,_k);}catch(e){}}else if(typeof _d.value==='function'){try{if(_cl(_fS,_d.value).indexOf('[native code]')!==-1)_cl(_sA,_b,_k);}catch(e){}}}['undefined','NaN','Infinity','eval','window','self','globalThis','top','parent','frames','document','location','navigator','history','screen','console','performance','crypto','localStorage','sessionStorage','caches','indexedDB','visualViewport','CSS','isSecureContext','origin','devicePixelRatio','innerWidth','innerHeight','outerWidth','outerHeight','scrollX','scrollY','pageXOffset','pageYOffset','screenX','screenY','screenLeft','screenTop','name','status','closed','length','opener','frameElement','customElements','speechSynthesis','navigation','scheduler','trustedTypes','cookieStore','setTimeout','clearTimeout','setInterval','clearInterval','requestAnimationFrame','cancelAnimationFrame','requestIdleCallback','cancelIdleCallback','queueMicrotask','structuredClone','fetch','atob','btoa','getComputedStyle','matchMedia','getSelection','scrollTo','scroll','scrollBy','postMessage','reportError','createImageBitmap','alert','confirm','prompt','open','close','focus','blur','print','stop','find','addEventListener','removeEventListener','dispatchEvent'].forEach(function(k){_cl(_sA,_b,k);});__c.isoBuiltins=_b;__c.getIsoProto=function(id,hw0){var __gw=__c.iso_worlds||(__c.iso_worlds=_cr(null));if(__gw[id])return __gw[id];var hw=hw0||globalThis,bag=_cr(null),bnd=_cr(null),_op=_O.prototype;var ok=function(p){return typeof p==='string'&&p.indexOf('__diting')!==0&&_cl(_sH,_b,p);};var fd=function(o,p){for(var c=o;c&&c!==_op;c=_gpo(c)){var d=_gopd(c,p);if(d)return d;}};var wf=function(p,v){return(typeof v==='function'&&!('prototype' in v)&&!(p.length>0&&p.charCodeAt(0)>=65&&p.charCodeAt(0)<=90))?(bnd[p]||(bnd[p]=_bd(v,hw))):v;};var pp=new _P(bag,{has:function(t,p){return _cl(_ho,t,p)||(typeof p!=='symbol'&&ok(p))||(p in t);},get:function(t,p,r){return _cl(_ho,t,p)?t[p]:typeof p==='symbol'?_rG(t,p,r):ok(p)?wf(p,_rG(hw,p,hw)):(p in t)?_rG(t,p,r):undefined;},set:function(t,p,v,r){if(r&&r!==pp){if(p==='location'||p==='name'||p==='status'){var d=fd(hw,p);if(d&&typeof d.set==='function'){_cl(d.set,hw,v);return true;}}return _rD(r,p,{value:v,writable:true,enumerable:true,configurable:true});}t[p]=v;return true;},deleteProperty:function(t,p){delete t[p];return true;},getOwnPropertyDescriptor:function(t,p){if(_cl(_ho,t,p))return _gopd(t,p);if(typeof p!=='string'||!ok(p))return undefined;var d=fd(hw,p);if(!d)return undefined;return{value:d.get?_cl(d.get,hw):wf(p,'value' in d?d.value:_rG(hw,p,hw)),writable:true,enumerable:!!d.enumerable,configurable:true};},ownKeys:function(t){var o=_rO(t),s=new _S(o);_cl(_sE,_b,function(k){if(!_cl(_sH,s,k)){_cl(_sA,s,k);o.push(k);}});return o;}});bag.__hostWin=hw;__gw[id]=pp;delete bag.__hostWin;return pp;};}"#;

type RemoteReplyVal = (
    EvalOutcome,
    Option<RemoteObjectInfo>,
    Vec<(String, String, String)>,
    bool,
);

fn inv(msg: impl Into<String>) -> BidiError {
    BidiError::invalid_argument(msg)
}

fn opt_array_capped<'a>(
    params: &'a Value,
    key: &str,
    max: usize,
) -> Result<&'a [Value], BidiError> {
    let Some(v) = params.get(key) else {
        return Ok(&[]);
    };
    let arr = v
        .as_array()
        .ok_or_else(|| inv(format!("'{key}' must be an array")))?;
    if arr.len() > max {
        return Err(inv(format!("'{key}' exceeds maximum length ({max})")));
    }
    Ok(arr)
}

/// Dispatch any `script.*` command for active session `sid`.
pub(crate) async fn dispatch(
    hub: &BidiHub,
    sid: &str,
    method: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    match method {
        "script.addPreloadScript" => handle_add_preload_script(hub, sid, params).await,
        "script.removePreloadScript" => handle_remove_preload_script(hub, sid, params).await,
        "script.evaluate" => handle_evaluate(hub, sid, params).await,
        "script.callFunction" => handle_call_function(hub, sid, params).await,
        "script.disown" => handle_disown(hub, sid, params).await,
        "script.getRealms" => handle_get_realms(hub, sid, params).await,
        _ => Err(BidiError::unknown_command(format!(
            "unknown script command: {method}"
        ))),
    }
}

#[derive(Debug, Clone)]
struct EvalSerOpts {
    max_depth: Option<u64>,
    max_dom_depth: Option<u64>,
    include_shadow_tree: String,
    ownership: String,
}

fn js_string_literal(s: &str) -> String {
    serde_json::to_string(s)
        .unwrap_or_else(|_| "\"\"".to_string())
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Deterministic positive V8 isolated-world id for a BiDi sandbox name,
/// disjoint from CDP's sequential world ids (`1, 2, ...`).
fn sandbox_world_id(sandbox: &str) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in sandbox.as_bytes() {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    1_000_000_000_i64 + (h % 1_000_000_000) as i64
}

async fn eval_remote(
    engine: &str,
    script: String,
    (await_promise, return_by_value, timeout_ms, privileged): (bool, bool, Option<u64>, bool),
) -> Result<RemoteReplyVal, BidiError> {
    send_command(engine, |reply| {
        if privileged {
            SessionCommand::EvalRemotePrivileged {
                script,
                await_promise,
                return_by_value,
                timeout_ms,
                reply,
            }
        } else {
            SessionCommand::EvalRemote {
                script,
                await_promise,
                return_by_value,
                timeout_ms,
                reply,
            }
        }
    })
    .await
    .map_err(BidiError::from_session_err)
}

async fn call_on_cmd(
    engine: &str,
    declaration: String,
    object_id: Option<String>,
    (await_promise, return_by_value, timeout_ms, privileged): (bool, bool, Option<u64>, bool),
) -> Result<RemoteReplyVal, BidiError> {
    let args = CallOnRequest {
        declaration,
        object_id,
        arguments: Vec::new(),
        by_value: false,
        await_promise,
        return_by_value,
        timeout_ms,
        receiver: None,
        arg_ids: Vec::new(),
    };
    send_command(engine, |reply| {
        if privileged {
            SessionCommand::CallOnPrivileged { args, reply }
        } else {
            SessionCommand::CallOn { args, reply }
        }
    })
    .await
    .map_err(BidiError::from_session_err)
}

async fn release_object_id(engine: &str, oid: &str) {
    let mut it = oid.split('.');
    let realm = it.next().and_then(|s| s.parse::<i64>().ok());
    let number = it.next().and_then(|s| s.parse::<i64>().ok());
    let canonical = realm.is_some() && number.is_some() && it.next().is_none();
    let _ = send_command(engine, |reply| SessionCommand::ReleaseObject {
        object_id: oid.to_string(),
        parts: HandleParts::Parts {
            realm,
            number,
            canonical,
        },
        reply,
    })
    .await;
}

fn req_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, BidiError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| inv(format!("missing string '{key}'")))
}

fn opt_str<'a>(params: &'a Value, key: &str) -> Result<Option<&'a str>, BidiError> {
    match params.get(key).filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| inv(format!("'{key}' must be a string"))),
    }
}

fn req_bool(params: &Value, key: &str) -> Result<bool, BidiError> {
    params
        .get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| inv(format!("missing boolean '{key}'")))
}

fn opt_depth(
    opts: &serde_json::Map<String, Value>,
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
            .ok_or_else(|| inv(format!("'{key}' must be a non-negative safe integer"))),
    }
}

fn parse_opt_non_empty_list(params: &Value, field: &str) -> Result<Option<Vec<String>>, BidiError> {
    let Some(val) = params.get(field).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let arr = val
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| inv(format!("'{field}' must be a non-empty array")))?;
    arr.iter()
        .map(|item| {
            item.as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    inv(format!(
                        "every entry in '{field}' must be a non-empty string"
                    ))
                })
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn parse_eval_ser_opts(params: &Value) -> Result<EvalSerOpts, BidiError> {
    let ownership = match params.get("resultOwnership") {
        None => "none",
        Some(v) => match v.as_str() {
            Some(s @ ("none" | "root")) => s,
            _ => return Err(inv("'resultOwnership' must be 'none' or 'root'")),
        },
    }
    .to_string();
    let (mut max_depth, mut max_dom_depth, mut include_shadow_tree) = (None, Some(0), "none");
    if let Some(raw_opts) = params.get("serializationOptions") {
        let opts = raw_opts
            .as_object()
            .ok_or_else(|| inv("'serializationOptions' must be an object"))?;
        max_depth = opt_depth(opts, "maxObjectDepth", None)?;
        max_dom_depth = opt_depth(opts, "maxDomDepth", Some(0))?;
        if let Some(v) = opts.get("includeShadowTree") {
            include_shadow_tree = match v.as_str() {
                Some(s @ ("none" | "open" | "all")) => s,
                _ => return Err(inv("'includeShadowTree' must be 'none', 'open', or 'all'")),
            };
        }
    }
    if params
        .get("userActivation")
        .is_some_and(|v| !v.is_boolean())
    {
        return Err(inv("'userActivation' must be a boolean"));
    }
    Ok(EvalSerOpts {
        max_depth,
        max_dom_depth,
        include_shadow_tree: include_shadow_tree.to_string(),
        ownership,
    })
}

/// Resolve `params["target"]` via `hub::resolve_target`, atomically emitting
/// `script.realmCreated` on the first creation of any `{ context, sandbox }`.
async fn resolve_script_target(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<BidiTargetRef, BidiError> {
    let target = params
        .get("target")
        .ok_or_else(|| inv("missing required 'target' parameter"))?;
    let obj = target
        .as_object()
        .ok_or_else(|| inv("'target' must be an object"))?;
    if obj.get("realm").is_some_and(|rv| !rv.is_string()) {
        return Err(inv("'realm' must be a string"));
    }
    if !obj.contains_key("realm")
        && let Some(cid) = obj.get("context").and_then(Value::as_str)
        && let Some(sb) = obj
            .get("sandbox")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        let mut guard = hub.lock().await;
        if let Some(session) = guard.sessions.get_mut(sid)
            && let Some(slot) = session.contexts.get_mut(cid)
            && !slot.sandbox_realms.contains_key(sb)
        {
            slot.sandbox_realms
                .insert(sb.to_string(), hub::new_realm_id());
            let uc = slot.user_context.clone();
            let info = hub::realm_info_json(slot, Some(sb));
            hub::emit_event_locked(session, Some(cid), Some(&uc), "script.realmCreated", info);
        }
    }
    hub::resolve_target(hub, sid, target).await
}

fn primitive_info_to_remote_value(info: &RemoteObjectInfo) -> Value {
    match info.js_type.as_str() {
        "undefined" => json!({ "type": "undefined" }),
        "object" if info.subtype.as_deref() == Some("null") => json!({ "type": "null" }),
        "boolean" => {
            json!({ "type": "boolean", "value": info.value.as_ref().and_then(Value::as_bool).unwrap_or(false) })
        }
        "string" => {
            json!({ "type": "string", "value": info.value.as_ref().and_then(Value::as_str).unwrap_or(&info.description) })
        }
        "number" => info
            .unserializable_value
            .as_ref()
            .map(|s| json!({ "type": "number", "value": s }))
            .or_else(|| {
                info.value
                    .as_ref()
                    .map(|v| json!({ "type": "number", "value": v }))
            })
            .unwrap_or_else(|| json!({ "type": "number", "value": 0 })),
        "bigint" => {
            let raw = info
                .unserializable_value
                .as_deref()
                .unwrap_or(&info.description);
            json!({ "type": "bigint", "value": raw.strip_suffix('n').unwrap_or(raw) })
        }
        "symbol" => json!({ "type": "symbol" }),
        "function" => json!({ "type": "function" }),
        _ => json!({ "type": "undefined" }),
    }
}

async fn serialize_outcome_info(
    engine: &str,
    info: &RemoteObjectInfo,
    opts: &EvalSerOpts,
    context_id: &str,
) -> Result<Value, BidiError> {
    let Some(ref oid) = info.object_id else {
        return Ok(primitive_info_to_remote_value(info));
    };
    let opts_json = json!({
        "maxDepth": opts.max_depth.map(|n| n.min(64)),
        "maxDomDepth": opts.max_dom_depth.map(|n| n.min(32)),
        "includeShadowTree": opts.include_shadow_tree,
        "ownership": opts.ownership,
        "contextId": context_id,
    });
    let decl = format!(
        "function(){{\"use strict\";{BIDI_SERIALIZE_HELPER_JS}return __bidiSerialize(this,{opts_json});}}"
    );
    let res = call_on_cmd(
        engine,
        decl,
        Some(oid.clone()),
        (false, true, Some(SERIALIZE_TIMEOUT_MS), true),
    )
    .await;
    release_object_id(engine, oid).await;
    let (wrapped, _, _, _) = res?;
    if let Some(ex) = wrapped.exception {
        return Err(BidiError::unknown_error(format!(
            "failed to serialize RemoteValue: {}",
            ex.description
        )));
    }
    Ok(wrapped
        .info
        .value
        .unwrap_or_else(|| json!({ "type": "undefined" })))
}

fn build_exception_details(exc: &ExceptionInfo, exception_rv: Value) -> (Value, String) {
    let text = if !exc.description.is_empty() {
        exc.description.clone()
    } else {
        exc.text().to_string()
    };
    let (line_num, col_num) = exc
        .own_frame()
        .map(|f| (f.line.saturating_sub(1), f.column.saturating_sub(1)))
        .unwrap_or((0, 0));
    let call_frames: Vec<Value> = exc
        .frames
        .iter()
        .map(|f| {
            let fn_name = f.text.trim().split_once(" (").map_or("", |(h, _)| h);
            let url = if matches!(f.script.as_str(), "<anonymous>" | "<script>") {
                ""
            } else {
                f.script.as_str()
            };
            json!({
                "columnNumber": f.column.saturating_sub(1),
                "functionName": fn_name,
                "lineNumber": f.line.saturating_sub(1),
                "url": url,
            })
        })
        .collect();
    let details = json!({
        "columnNumber": col_num,
        "exception": exception_rv,
        "lineNumber": line_num,
        "stackTrace": { "callFrames": call_frames },
        "text": text,
    });
    (details, text)
}

async fn finish_eval_outcome(
    hub: &BidiHub,
    sid: &str,
    target: &BidiTargetRef,
    outcome: EvalOutcome,
    calls: Vec<(String, String, String)>,
    opts: &EvalSerOpts,
) -> Result<Value, BidiError> {
    hub::emit_console_calls(hub, sid, &target.context_id, calls).await;
    if let Some(exc) = outcome.exception {
        let exc_rv = serialize_outcome_info(
            &target.engine_session,
            &outcome.info,
            opts,
            &target.context_id,
        )
        .await
        .unwrap_or_else(|_| {
            if exc.is_error {
                json!({ "type": "error" })
            } else if !exc.description.is_empty() {
                json!({ "type": "string", "value": exc.description })
            } else {
                primitive_info_to_remote_value(&outcome.info)
            }
        });
        let (details, text) = build_exception_details(&exc, exc_rv);
        let entry = super::log::javascript_exception_to_log_entry(
            &text,
            &target.context_id,
            &target.realm_id,
            hub::now_millis(),
        );
        hub::emit_event(
            hub,
            sid,
            Some(&target.context_id),
            Some(&target.user_context),
            "log.entryAdded",
            entry,
        )
        .await;
        return Ok(
            json!({ "type": "exception", "realm": target.realm_id, "exceptionDetails": details }),
        );
    }
    let result = serialize_outcome_info(
        &target.engine_session,
        &outcome.info,
        opts,
        &target.context_id,
    )
    .await?;
    Ok(json!({ "type": "success", "realm": target.realm_id, "result": result }))
}

pub(crate) async fn handle_evaluate(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let expression = req_str(params, "expression")?.to_string();
    let await_promise = req_bool(params, "awaitPromise")?;
    let opts = parse_eval_ser_opts(params)?;
    let target = resolve_script_target(hub, sid, params).await?;
    let (script, privileged) = if let Some(ref sb) = target.sandbox {
        let wid = sandbox_world_id(sb);
        let expr_lit = js_string_literal(&expression);
        // `evalIsolatedWorld` drops privilege via `without_cdp_bridge_privileged`.
        (
            format!(
                "(function(){{var __c=globalThis.__diting_cdp;{ENSURE_ISO_PROTO_JS}var __p=__c.getIsoProto({wid},globalThis);return __c.evalIsolatedWorld({wid},null,__p,{expr_lit});}})()"
            ),
            true,
        )
    } else {
        (expression, false)
    };
    let (outcome, _, calls, _) = eval_remote(
        &target.engine_session,
        script,
        (await_promise, false, None, privileged),
    )
    .await?;
    finish_eval_outcome(hub, sid, &target, outcome, calls, &opts).await
}

pub(crate) async fn handle_call_function(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let function_decl = req_str(params, "functionDeclaration")?.to_string();
    let await_promise = req_bool(params, "awaitPromise")?;
    let opts = parse_eval_ser_opts(params)?;

    let mut channels: Vec<BidiChannelBinding> = Vec::new();
    let this_expr = params
        .get("this")
        .map(|v| local_value_to_js_expr(v, &mut channels))
        .transpose()?;
    let arg_exprs = opt_array_capped(params, "arguments", MAX_CALL_ARGUMENTS)?
        .iter()
        .map(|item| local_value_to_js_expr(item, &mut channels))
        .collect::<Result<Vec<_>, _>>()?;

    let target = resolve_script_target(hub, sid, params).await?;
    // Step 1 (privileged): materialize `{ thisVal, argsArr }` (`sharedId`, `handle`, `channel`).
    let setup_oid = if this_expr.is_some() || !arg_exprs.is_empty() {
        let setup_script = format!(
            "(function(){{return {{thisVal:({}),argsArr:[{}]}};}})()",
            this_expr.as_deref().unwrap_or("undefined"),
            arg_exprs.join(",")
        );
        let (setup_out, _, setup_calls, _) = eval_remote(
            &target.engine_session,
            setup_script,
            (false, false, Some(SERIALIZE_TIMEOUT_MS), true),
        )
        .await?;
        hub::emit_console_calls(hub, sid, &target.context_id, setup_calls).await;
        if let Some(ex) = setup_out.exception {
            if let Some(ref oid) = setup_out.info.object_id {
                release_object_id(&target.engine_session, oid).await;
            }
            if ex.description.contains("__DITING_BIDI_NO_SUCH_NODE__") {
                return Err(BidiError::no_such_node(
                    "sharedId node not found or detached",
                ));
            }
            if ex.description.contains("__DITING_BIDI_NO_SUCH_HANDLE__") {
                return Err(BidiError::no_such_handle("unknown remote handle"));
            }
            return Err(inv(format!(
                "failed to deserialize callFunction arguments: {}",
                ex.description
            )));
        }
        setup_out.info.object_id
    } else {
        None
    };

    // Step 2 (unprivileged): invoke `functionDeclaration` in main world or sandbox.
    let recv_args = if setup_oid.is_some() {
        "this.thisVal,this.argsArr"
    } else {
        "undefined,[]"
    };
    let (decl, privileged) = if let Some(ref sb) = target.sandbox {
        let (wid, decl_lit) = (sandbox_world_id(sb), js_string_literal(&function_decl));
        (
            format!(
                "function(){{var __c=globalThis.__diting_cdp;{ENSURE_ISO_PROTO_JS}var __p=__c.getIsoProto({wid},globalThis);return __c.callIsolatedWorld({wid},null,__p,{decl_lit},{recv_args});}}"
            ),
            true,
        )
    } else {
        (
            format!(
                "function(){{var __diting_bidi_fn=(\n{function_decl}\n);if(typeof __diting_bidi_fn!=='function')throw new TypeError('Given expression does not evaluate to a function');return __diting_bidi_fn.apply({recv_args});}}"
            ),
            false,
        )
    };
    let run_res = call_on_cmd(
        &target.engine_session,
        decl,
        setup_oid.clone(),
        (await_promise, false, None, privileged),
    )
    .await;
    if let Some(ref soid) = setup_oid {
        release_object_id(&target.engine_session, soid).await;
    }
    let (outcome, _, calls, _) = run_res?;
    // Step 3 (privileged): serialize result or exception and forward console/channel calls.
    finish_eval_outcome(hub, sid, &target, outcome, calls, &opts).await
}

pub(crate) async fn handle_get_realms(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let context_filter = opt_str(params, "context")?.map(str::to_string);
    let type_filter = opt_str(params, "type")?;
    if let Some(t) = type_filter
        && !"window|dedicated-worker|shared-worker|service-worker|worker|paint-worklet|audio-worklet|worklet"
            .split('|')
            .any(|v| v == t)
    {
        return Err(inv(format!("invalid realm type: {t}")));
    }
    let guard = hub.lock().await;
    let session = guard
        .sessions
        .get(sid)
        .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
    if let Some(ref cid) = context_filter
        && !session.contexts.contains_key(cid)
    {
        return Err(BidiError::no_such_frame(format!(
            "unknown browsing context: {cid}"
        )));
    }
    if type_filter.is_some_and(|t| t != "window") {
        return Ok(json!({ "realms": [] }));
    }
    let mut realms = Vec::new();
    let cids: Vec<&str> = match context_filter.as_deref() {
        Some(cid) => vec![cid],
        None => session.context_order.iter().map(String::as_str).collect(),
    };
    for cid in cids {
        if let Some(slot) = session.contexts.get(cid) {
            realms.push(hub::realm_info_json(slot, None));
            let mut sbs: Vec<&String> = slot.sandbox_realms.keys().collect();
            sbs.sort();
            for sb in sbs {
                realms.push(hub::realm_info_json(slot, Some(sb)));
            }
        }
    }
    Ok(json!({ "realms": realms }))
}

fn compile_init_script_source(
    function_decl: &str,
    channel_fn_exprs: &[String],
    sandbox: Option<&str>,
) -> (String, bool) {
    if let Some(sb) = sandbox {
        let (wid, decl_lit, args_js) = (
            sandbox_world_id(sb),
            js_string_literal(function_decl),
            channel_fn_exprs.join(","),
        );
        return (
            format!(
                "(function(){{var __c=globalThis.__diting_cdp;if(!__c||typeof __c.callIsolatedWorld!=='function')return;{ENSURE_ISO_PROTO_JS}var __a=[{args_js}];var __p=__c.getIsoProto({wid},globalThis);__c.callIsolatedWorld({wid},null,__p,{decl_lit},undefined,__a);}})();"
            ),
            true,
        );
    }
    if !channel_fn_exprs.is_empty() {
        let (decl_lit, args_js) = (js_string_literal(function_decl), channel_fn_exprs.join(","));
        // Mint channel emitters while privileged, then drop privilege through
        // `EventTarget.dispatchEvent` before compiling the JSON-escaped declaration.
        return (
            format!(
                "(function(){{var __a=[{args_js}];var __d={decl_lit};var __et=new EventTarget();__et.addEventListener('__r',function(){{var __f=(0,eval)('('+__d+'\\n)');if(typeof __f==='function')__f.apply(globalThis,__a);}});__et.dispatchEvent(new Event('__r'));}})();"
            ),
            true,
        );
    }
    (
        format!(
            "(function(){{var __diting_bidi_fn=(\n{function_decl}\n);if(typeof __diting_bidi_fn==='function')__diting_bidi_fn.call(globalThis);}})();"
        ),
        false,
    )
}

pub(crate) async fn handle_add_preload_script(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let function_decl = req_str(params, "functionDeclaration")?.to_string();
    let raw_args = opt_array_capped(params, "arguments", MAX_PRELOAD_ARGUMENTS)?.to_vec();
    let mut channels: Vec<BidiChannelBinding> = Vec::new();
    let mut channel_fn_exprs = Vec::with_capacity(raw_args.len());
    for arg in &raw_args {
        let obj = arg
            .as_object()
            .ok_or_else(|| inv("preload script arguments must be ChannelValue objects"))?;
        if obj.get("type").and_then(Value::as_str) != Some("channel")
            || obj.contains_key("sharedId")
            || obj.contains_key("handle")
        {
            return Err(inv("preload script arguments must have type 'channel'"));
        }
        channel_fn_exprs.push(local_value_to_js_expr(arg, &mut channels)?);
    }

    let contexts = parse_opt_non_empty_list(params, "contexts")?;
    let user_contexts = parse_opt_non_empty_list(params, "userContexts")?;
    if contexts.is_some() && user_contexts.is_some() {
        return Err(inv("'contexts' and 'userContexts' are mutually exclusive"));
    }
    let sandbox = opt_str(params, "sandbox")?
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let (compiled_source, needs_priv) =
        compile_init_script_source(&function_decl, &channel_fn_exprs, sandbox.as_deref());

    let (script_id, targets): (String, Vec<(String, String)>) = {
        let mut guard = hub.lock().await;
        let session = guard
            .sessions
            .get(sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        for cid in contexts.iter().flatten() {
            if !session.contexts.contains_key(cid) {
                return Err(BidiError::no_such_frame(format!(
                    "unknown browsing context: {cid}"
                )));
            }
        }
        for uc in user_contexts.iter().flatten() {
            if !session.user_contexts.contains_key(uc) {
                return Err(BidiError::no_such_user_context(format!(
                    "unknown user context: {uc}"
                )));
            }
        }
        let targets = session
            .contexts
            .values()
            .filter(|slot| {
                contexts
                    .as_ref()
                    .is_none_or(|c| c.iter().any(|x| x == &slot.context_id))
                    && user_contexts
                        .as_ref()
                        .is_none_or(|u| u.iter().any(|x| x == &slot.user_context))
            })
            .map(|slot| (slot.context_id.clone(), slot.engine_session.clone()))
            .collect();
        (guard.alloc_script_id(), targets)
    };

    let mut engine_script_ids = HashMap::new();
    for (cid, engine) in targets {
        let pfx = if needs_priv {
            "__diting_bidi_preload"
        } else {
            "bidi"
        };
        let eng_id = format!("{pfx}:{script_id}:{cid}");
        if hub::install_bidi_init_script_on_context(
            &engine,
            eng_id.clone(),
            compiled_source.clone(),
        )
        .await
        .is_ok()
        {
            engine_script_ids.insert(cid, eng_id);
        }
    }

    let mut guard = hub.lock().await;
    let session = guard
        .sessions
        .get_mut(sid)
        .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
    session.bidi_init_scripts.insert(
        script_id.clone(),
        BidiInitScript {
            id: script_id.clone(),
            engine_script_ids,
            function_decl,
            arguments: raw_args,
            contexts,
            user_contexts,
            sandbox,
            compiled_source,
        },
    );
    Ok(json!({ "script": script_id }))
}

pub(crate) async fn handle_remove_preload_script(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let script_id = req_str(params, "script")
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| inv("missing non-empty string 'script'"))?;
    let to_remove: Vec<(String, String)> = {
        let mut guard = hub.lock().await;
        let session = guard
            .sessions
            .get_mut(sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        let removed = session.bidi_init_scripts.remove(script_id).ok_or_else(|| {
            BidiError::no_such_script(format!("unknown preload script: {script_id}"))
        })?;
        removed
            .engine_script_ids
            .into_iter()
            .filter_map(|(cid, eng_id)| {
                session
                    .contexts
                    .get(&cid)
                    .map(|slot| (slot.engine_session.clone(), eng_id))
            })
            .collect()
    };
    for (engine, identifier) in to_remove {
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: PageOp::RemoveInitScript { identifier },
            reply,
        })
        .await;
    }
    Ok(json!({}))
}

pub(crate) async fn handle_disown(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let handles_val = params
        .get("handles")
        .and_then(Value::as_array)
        .ok_or_else(|| inv("missing array 'handles'"))?;
    if handles_val.len() > MAX_DISOWN_HANDLES {
        return Err(inv(format!(
            "'handles' exceeds maximum length ({MAX_DISOWN_HANDLES})"
        )));
    }
    let handles: Vec<String> = handles_val
        .iter()
        .map(|h| {
            h.as_str()
                .map(str::to_string)
                .ok_or_else(|| inv("every handle must be a string"))
        })
        .collect::<Result<_, _>>()?;
    let target = resolve_script_target(hub, sid, params).await?;
    if handles.is_empty() {
        return Ok(json!({}));
    }
    let handles_json = serde_json::to_string(&handles).unwrap_or_else(|_| "[]".to_string());
    let script = format!(
        "(function(){{var __m=globalThis.__diting_bidi_handles;var __hs={handles_json};if(__m instanceof Map){{for(var i=0;i<__hs.length;i++)__m.delete(__hs[i]);}}return true;}})()"
    );
    let _ = eval_remote(
        &target.engine_session,
        script,
        (false, true, Some(SERIALIZE_TIMEOUT_MS), true),
    )
    .await;
    for h in &handles {
        release_object_id(&target.engine_session, h).await;
    }
    Ok(json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt as _, StreamExt as _};
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    type Ws = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    async fn start_bidi_ws() -> (Ws, tokio::task::JoinHandle<()>, String) {
        let app = super::super::routes_with_webdriver();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/session"))
            .await
            .unwrap();
        let new_resp = send_cmd(&mut ws, 1, "session.new", json!({ "capabilities": {} })).await;
        assert_eq!(new_resp["type"], "success", "{new_resp}");
        let realms = send_cmd(&mut ws, 2, "script.getRealms", json!({})).await;
        assert_eq!(realms["type"], "success", "{realms}");
        let ctx_id = realms["result"]["realms"][0]["context"]
            .as_str()
            .unwrap()
            .to_string();
        (ws, server, ctx_id)
    }

    async fn send_cmd(ws: &mut Ws, id: u64, method: &str, params: Value) -> Value {
        ws.send(WsMsg::Text(
            json!({ "id": id, "method": method, "params": params })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        loop {
            let raw = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
                .await
                .expect("timed out waiting for BiDi reply")
                .unwrap()
                .unwrap()
                .into_text()
                .unwrap();
            let v: Value = serde_json::from_str(&raw).unwrap();
            if v.get("id").and_then(Value::as_u64) == Some(id) {
                return v;
            }
        }
    }

    async fn send_cmd_and_collect_events(
        ws: &mut Ws,
        id: u64,
        method: &str,
        params: Value,
    ) -> (Value, Vec<Value>) {
        ws.send(WsMsg::Text(
            json!({ "id": id, "method": method, "params": params })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        let mut events = Vec::new();
        loop {
            let raw = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
                .await
                .expect("timed out waiting for BiDi frame")
                .unwrap()
                .unwrap()
                .into_text()
                .unwrap();
            let v: Value = serde_json::from_str(&raw).unwrap();
            if v.get("type").and_then(Value::as_str) == Some("event") {
                events.push(v);
                continue;
            }
            if v.get("id").and_then(Value::as_u64) == Some(id) {
                return (v, events);
            }
        }
    }

    #[tokio::test]
    async fn script_evaluate_types_exceptions_logs_and_security() {
        let (mut ws, server, ctx) = start_bidi_ws().await;
        let sub = send_cmd(
            &mut ws,
            10,
            "session.subscribe",
            json!({ "events": ["log.entryAdded", "script"] }),
        )
        .await;
        assert_eq!(sub["type"], "success", "{sub}");

        // 1. Primitives, special numbers, BigInt, cyclic object, DOM node, awaitPromise.
        let r = send_cmd(
            &mut ws,
            11,
            "script.evaluate",
            json!({
                "expression": "({ n: 42, neg0: -0, nan: NaN, inf: Infinity, bi: 9007199254740993n, d: new Date('2025-01-02T03:04:05.000Z'), rx: /abc/gi, s: new Set([1, 2]), m: new Map([['k', true]]) })",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(r["type"], "success", "{r}");
        assert_eq!(r["result"]["type"], "success", "{r}");
        assert_eq!(r["result"]["result"]["type"], "object");
        let pairs = r["result"]["result"]["value"].as_array().unwrap();
        let find = |k: &str| {
            pairs
                .iter()
                .find(|p| p[0] == k)
                .map(|p| p[1].clone())
                .unwrap()
        };
        assert_eq!(find("n"), json!({ "type": "number", "value": 42 }));
        assert_eq!(find("neg0"), json!({ "type": "number", "value": "-0" }));
        assert_eq!(find("nan"), json!({ "type": "number", "value": "NaN" }));
        assert_eq!(
            find("inf"),
            json!({ "type": "number", "value": "Infinity" })
        );
        assert_eq!(
            find("bi"),
            json!({ "type": "bigint", "value": "9007199254740993" })
        );
        assert_eq!(
            find("d"),
            json!({ "type": "date", "value": "2025-01-02T03:04:05.000Z" })
        );
        assert_eq!(
            find("rx"),
            json!({ "type": "regexp", "value": { "pattern": "abc", "flags": "gi" } })
        );

        // 2. Security invariant: unprivileged evaluate must NEVER see `__diting_cdp`.
        let sec = send_cmd(
            &mut ws,
            12,
            "script.evaluate",
            json!({
                "expression": "typeof globalThis.__diting_cdp",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(
            sec["result"]["result"],
            json!({ "type": "string", "value": "undefined" }),
            "{sec}"
        );

        // 3. awaitPromise: true resolves Promise; false returns `{ type: "promise" }`.
        let pr_no = send_cmd(
            &mut ws,
            13,
            "script.evaluate",
            json!({
                "expression": "Promise.resolve(7)",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(pr_no["result"]["result"]["type"], "promise", "{pr_no}");

        let pr_yes = send_cmd(
            &mut ws,
            14,
            "script.evaluate",
            json!({
                "expression": "Promise.resolve(7)",
                "target": { "context": ctx },
                "awaitPromise": true
            }),
        )
        .await;
        assert_eq!(
            pr_yes["result"]["result"],
            json!({ "type": "number", "value": 7 }),
            "{pr_yes}"
        );

        // 4. console.log inside script.evaluate emits log.entryAdded.
        let (log_res, log_evs) = send_cmd_and_collect_events(
            &mut ws,
            15,
            "script.evaluate",
            json!({
                "expression": "console.warn('bidi-warn'); 1",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(log_res["result"]["type"], "success", "{log_res}");
        assert!(
            log_evs.iter().any(|e| e["method"] == "log.entryAdded"
                && e["params"]["type"] == "console"
                && e["params"]["level"] == "warn"
                && e["params"]["text"] == "bidi-warn"),
            "expected log.entryAdded in {log_evs:?}"
        );

        // 5. Thrown exception returns `{ type: "exception", exceptionDetails }` + javascript log.
        let (exc_res, exc_evs) = send_cmd_and_collect_events(
            &mut ws,
            16,
            "script.evaluate",
            json!({
                "expression": "throw new Error('boom-bidi')",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(exc_res["result"]["type"], "exception", "{exc_res}");
        assert!(
            exc_res["result"]["exceptionDetails"]["text"]
                .as_str()
                .unwrap_or("")
                .contains("boom-bidi"),
            "{exc_res}"
        );
        assert_eq!(
            exc_res["result"]["exceptionDetails"]["exception"]["type"],
            "error"
        );
        assert!(
            exc_evs.iter().any(|e| e["method"] == "log.entryAdded"
                && e["params"]["type"] == "javascript"
                && e["params"]["level"] == "error"),
            "expected javascript log.entryAdded in {exc_evs:?}"
        );

        // 6. Symbol with resultOwnership: "root" stays unboxed (`type: "symbol"`) and gets a handle.
        let sym_r = send_cmd(
            &mut ws,
            17,
            "script.evaluate",
            json!({
                "expression": "Symbol('s')",
                "target": { "context": ctx },
                "awaitPromise": false,
                "resultOwnership": "root"
            }),
        )
        .await;
        assert_eq!(sym_r["result"]["result"]["type"], "symbol", "{sym_r}");
        assert!(sym_r["result"]["result"]["handle"].is_string(), "{sym_r}");

        // 7. Rejected promise with awaitPromise: true returns `{ type: "exception" }`.
        let rej_r = send_cmd(
            &mut ws,
            18,
            "script.evaluate",
            json!({
                "expression": "Promise.reject('rejected-reason')",
                "target": { "context": ctx },
                "awaitPromise": true
            }),
        )
        .await;
        assert_eq!(rej_r["result"]["type"], "exception", "{rej_r}");
        assert_eq!(
            rej_r["result"]["exceptionDetails"]["exception"],
            json!({ "type": "string", "value": "rejected-reason" }),
            "{rej_r}"
        );

        // 8. serializationOptions respects maxObjectDepth and maxDomDepth.
        let dep_r = send_cmd(
            &mut ws,
            19,
            "script.evaluate",
            json!({
                "expression": "({ a: { b: 1 } })",
                "target": { "context": ctx },
                "awaitPromise": false,
                "serializationOptions": { "maxObjectDepth": 1 }
            }),
        )
        .await;
        assert_eq!(
            dep_r["result"]["result"],
            json!({ "type": "object", "value": [["a", { "type": "object" }]] }),
            "{dep_r}"
        );

        // 9. Missing awaitPromise is invalid argument.
        let bad = send_cmd(
            &mut ws,
            20,
            "script.evaluate",
            json!({ "expression": "1", "target": { "context": ctx } }),
        )
        .await;
        assert_eq!(bad["type"], "error");
        assert_eq!(bad["error"], "invalid argument");

        let _ = send_cmd(&mut ws, 99, "session.end", json!({})).await;
        server.abort();
    }

    #[tokio::test]
    async fn script_call_function_channels_handles_disown_and_sandboxes() {
        let (mut ws, server, ctx) = start_bidi_ws().await;
        let sub = send_cmd(
            &mut ws,
            10,
            "session.subscribe",
            json!({ "events": ["script"] }),
        )
        .await;
        assert_eq!(sub["type"], "success", "{sub}");

        // 1. Create a DOM node and acquire a root handle via resultOwnership: "root".
        let node_r = send_cmd(
            &mut ws,
            11,
            "script.evaluate",
            json!({
                "expression": "(() => { const d = document.createElement('div'); d.id = 'target'; d.textContent = 'hi'; document.body.appendChild(d); return d; })()",
                "target": { "context": ctx },
                "awaitPromise": false,
                "resultOwnership": "root"
            }),
        )
        .await;
        assert_eq!(node_r["result"]["result"]["type"], "node", "{node_r}");
        let shared_id = node_r["result"]["result"]["sharedId"]
            .as_str()
            .unwrap()
            .to_string();
        let handle_id = node_r["result"]["result"]["handle"]
            .as_str()
            .unwrap()
            .to_string();

        // 2. callFunction with sharedId `this`, handle arg, channel arg, and security check.
        let (call_r, call_evs) = send_cmd_and_collect_events(
            &mut ws,
            12,
            "script.callFunction",
            json!({
                "functionDeclaration": "function(sameNode, send) { send({ id: this.id, same: this === sameNode, cdp: typeof globalThis.__diting_cdp }); return this.textContent + '!'; }",
                "target": { "context": ctx },
                "this": { "sharedId": shared_id },
                "arguments": [
                    { "handle": handle_id },
                    { "type": "channel", "value": { "channel": "ch-1" } }
                ],
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(
            call_r["result"]["result"],
            json!({ "type": "string", "value": "hi!" }),
            "{call_r}"
        );
        let ch_ev = call_evs
            .iter()
            .find(|e| e["method"] == "script.message" && e["params"]["channel"] == "ch-1")
            .expect("expected script.message for ch-1");
        let ch_pairs = ch_ev["params"]["data"]["value"].as_array().unwrap();
        assert!(ch_pairs.contains(&json!(["id", { "type": "string", "value": "target" }])));
        assert!(ch_pairs.contains(&json!(["same", { "type": "boolean", "value": true }])));
        assert!(ch_pairs.contains(&json!(["cdp", { "type": "string", "value": "undefined" }])));

        // 3. disown releases handle -> subsequent callFunction gets `no such handle`.
        let dis = send_cmd(
            &mut ws,
            13,
            "script.disown",
            json!({ "handles": [handle_id], "target": { "context": ctx } }),
        )
        .await;
        assert_eq!(dis["type"], "success", "{dis}");

        let gone = send_cmd(
            &mut ws,
            14,
            "script.callFunction",
            json!({
                "functionDeclaration": "(x) => x",
                "target": { "context": ctx },
                "arguments": [{ "handle": handle_id }],
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(gone["type"], "error", "{gone}");
        assert_eq!(gone["error"], "no such handle");

        // 4. Sandbox isolation + script.realmCreated emitted once + getRealms.
        let _ = send_cmd(
            &mut ws,
            15,
            "script.evaluate",
            json!({
                "expression": "window.sharedKey = 'main-val'",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        let (sb1_r, sb1_evs) = send_cmd_and_collect_events(
            &mut ws,
            16,
            "script.evaluate",
            json!({
                "expression": "window.sbOnly = 99; [typeof window.sharedKey, document.getElementById('target').id, typeof globalThis.__diting_cdp]",
                "target": { "context": ctx, "sandbox": "sb-alpha" },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(sb1_r["result"]["type"], "success", "{sb1_r}");
        let sb_realm = sb1_r["result"]["realm"].as_str().unwrap().to_string();
        assert_eq!(
            sb1_r["result"]["result"]["value"],
            json!([
                { "type": "string", "value": "undefined" },
                { "type": "string", "value": "target" },
                { "type": "string", "value": "undefined" }
            ]),
            "{sb1_r}"
        );
        assert_eq!(
            sb1_evs
                .iter()
                .filter(|e| e["method"] == "script.realmCreated"
                    && e["params"]["sandbox"] == "sb-alpha")
                .count(),
            1,
            "expected exactly one realmCreated: {sb1_evs:?}"
        );

        // Second call into the same sandbox via `{ realm }` sees `window.sbOnly` and does not re-emit realmCreated.
        let (sb2_r, sb2_evs) = send_cmd_and_collect_events(
            &mut ws,
            17,
            "script.callFunction",
            json!({
                "functionDeclaration": "function(add) { return window.sbOnly + add; }",
                "target": { "realm": sb_realm },
                "arguments": [{ "type": "number", "value": 1 }],
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(
            sb2_r["result"]["result"],
            json!({ "type": "number", "value": 100 }),
            "{sb2_r}"
        );
        assert!(
            !sb2_evs.iter().any(|e| e["method"] == "script.realmCreated"),
            "{sb2_evs:?}"
        );

        // Main world still cannot see `window.sbOnly`.
        let main_chk = send_cmd(
            &mut ws,
            18,
            "script.evaluate",
            json!({
                "expression": "typeof window.sbOnly",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(
            main_chk["result"]["result"],
            json!({ "type": "string", "value": "undefined" }),
            "{main_chk}"
        );

        // getRealms lists both default window realm and sandbox realm, and validates filters.
        let realms = send_cmd(&mut ws, 19, "script.getRealms", json!({ "context": ctx })).await;
        assert_eq!(realms["result"]["realms"].as_array().unwrap().len(), 2);

        let workers = send_cmd(&mut ws, 20, "script.getRealms", json!({ "type": "worker" })).await;
        assert_eq!(workers["result"]["realms"], json!([]));

        let bad_type = send_cmd(&mut ws, 21, "script.getRealms", json!({ "type": "bogus" })).await;
        assert_eq!(bad_type["type"], "error");
        assert_eq!(bad_type["error"], "invalid argument");

        let bad_ctx = send_cmd(
            &mut ws,
            22,
            "script.getRealms",
            json!({ "context": "nonexistent-ctx" }),
        )
        .await;
        assert_eq!(bad_ctx["type"], "error");
        assert_eq!(bad_ctx["error"], "no such frame");

        // Bogus sharedId returns `no such node`.
        let bad_node = send_cmd(
            &mut ws,
            23,
            "script.callFunction",
            json!({
                "functionDeclaration": "function() { return this; }",
                "target": { "context": ctx },
                "this": { "sharedId": "el-999999" },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(bad_node["type"], "error", "{bad_node}");
        assert_eq!(bad_node["error"], "no such node");

        // Channel inside sandbox delivers script.message without exposing __diting_cdp.
        let (sb_ch_r, sb_ch_evs) = send_cmd_and_collect_events(
            &mut ws,
            24,
            "script.callFunction",
            json!({
                "functionDeclaration": "function(send) { send({ from: 'sb', cdp: typeof globalThis.__diting_cdp }); return 7; }",
                "target": { "context": ctx, "sandbox": "sb-alpha" },
                "arguments": [{ "type": "channel", "value": { "channel": "sb-msg" } }],
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(
            sb_ch_r["result"]["result"],
            json!({ "type": "number", "value": 7 }),
            "{sb_ch_r}"
        );
        assert!(
            sb_ch_evs
                .iter()
                .any(|e| e["method"] == "script.message" && e["params"]["channel"] == "sb-msg"),
            "expected sb-msg script.message in {sb_ch_evs:?}"
        );

        let _ = send_cmd(&mut ws, 99, "session.end", json!({})).await;
        server.abort();
    }

    #[tokio::test]
    async fn script_preload_scripts_validate_and_run_on_navigation() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use http_body_util::BodyExt as _;
        use tower::ServiceExt as _;

        let _net = crate::server::test_util::net_env_guard();
        let (port, _hits) = crate::server::test_util::recording_server(&[
            (
                "GET /p1",
                "<!doctype html><html><body><p>p1</p></body></html>",
            ),
            (
                "GET /p2",
                "<!doctype html><html><body><p>p2</p></body></html>",
            ),
        ]);
        let url1 = format!("http://127.0.0.1:{port}/p1");
        let url2 = format!("http://127.0.0.1:{port}/p2");

        let app = super::super::routes_with_webdriver();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app_srv = app.clone();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app_srv).await;
        });

        let create_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/session")
                    .header("host", addr.to_string())
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"capabilities": {"alwaysMatch": {"webSocketUrl": true}}})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_resp.status(), StatusCode::OK);
        let created: Value =
            serde_json::from_slice(&create_resp.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        let sid = created["value"]["sessionId"].as_str().unwrap().to_string();
        let ws_url = created["value"]["capabilities"]["webSocketUrl"]
            .as_str()
            .unwrap()
            .to_string();

        let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
        let realms = send_cmd(&mut ws, 1, "script.getRealms", json!({})).await;
        let ctx = realms["result"]["realms"][0]["context"]
            .as_str()
            .unwrap()
            .to_string();

        let sub = send_cmd(
            &mut ws,
            2,
            "session.subscribe",
            json!({ "events": ["script.message"] }),
        )
        .await;
        assert_eq!(sub["type"], "success", "{sub}");

        // Non-channel argument is rejected.
        let bad_arg = send_cmd(
            &mut ws,
            3,
            "script.addPreloadScript",
            json!({
                "functionDeclaration": "() => {}",
                "arguments": [{ "type": "string", "value": "not-a-channel" }]
            }),
        )
        .await;
        assert_eq!(bad_arg["type"], "error");
        assert_eq!(bad_arg["error"], "invalid argument");

        // Both contexts and userContexts is rejected.
        let bad_scope = send_cmd(
            &mut ws,
            4,
            "script.addPreloadScript",
            json!({
                "functionDeclaration": "() => {}",
                "contexts": [ctx],
                "userContexts": ["default"]
            }),
        )
        .await;
        assert_eq!(bad_scope["type"], "error");
        assert_eq!(bad_scope["error"], "invalid argument");

        // Register: (a) channel-bearing main-world preload, (b) sandbox preload, (c) breakout attempt.
        let added_ch = send_cmd(
            &mut ws,
            5,
            "script.addPreloadScript",
            json!({
                "functionDeclaration": "function(ch) { window.__preloaded = 42; ch({ cdp: typeof globalThis.__diting_cdp, ok: true }); }",
                "arguments": [{ "type": "channel", "value": { "channel": "pre-ch" } }],
                "contexts": [ctx]
            }),
        )
        .await;
        assert_eq!(added_ch["type"], "success", "{added_ch}");
        let script_ch_id = added_ch["result"]["script"].as_str().unwrap().to_string();

        let added_sb = send_cmd(
            &mut ws,
            6,
            "script.addPreloadScript",
            json!({
                "functionDeclaration": "function(ch) { window.__sbPre = 77; ch({ sbCdp: typeof globalThis.__diting_cdp }); }",
                "arguments": [{ "type": "channel", "value": { "channel": "sb-pre-ch" } }],
                "sandbox": "sb-pre",
                "contexts": [ctx]
            }),
        )
        .await;
        assert_eq!(added_sb["type"], "success", "{added_sb}");
        let script_sb_id = added_sb["result"]["script"].as_str().unwrap().to_string();

        let added_evil = send_cmd(
            &mut ws,
            7,
            "script.addPreloadScript",
            json!({
                "functionDeclaration": "function(){}}); globalThis.__escaped = typeof globalThis.__diting_cdp; (function(){",
                "arguments": [{ "type": "channel", "value": { "channel": "evil-ch" } }],
                "contexts": [ctx]
            }),
        )
        .await;
        assert_eq!(added_evil["type"], "success", "{added_evil}");
        let script_evil_id = added_evil["result"]["script"].as_str().unwrap().to_string();

        // Navigate via Classic WebDriver POST /session/:sid/url.
        let nav_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/session/{sid}/url"))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "url": url1 }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(nav_resp.status(), StatusCode::OK);

        // Verify preloads ran, channel messages fired, sandbox is isolated, and breakout failed.
        let (chk_main, mut evs) = send_cmd_and_collect_events(
            &mut ws,
            8,
            "script.evaluate",
            json!({
                "expression": "[window.__preloaded, typeof window.__sbPre, typeof window.__escaped]",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(
            chk_main["result"]["result"]["value"],
            json!([
                { "type": "number", "value": 42 },
                { "type": "string", "value": "undefined" },
                { "type": "string", "value": "undefined" }
            ]),
            "{chk_main}"
        );

        let (chk_sb, more_evs) = send_cmd_and_collect_events(
            &mut ws,
            9,
            "script.evaluate",
            json!({
                "expression": "window.__sbPre",
                "target": { "context": ctx, "sandbox": "sb-pre" },
                "awaitPromise": false
            }),
        )
        .await;
        evs.extend(more_evs);
        assert_eq!(
            chk_sb["result"]["result"],
            json!({ "type": "number", "value": 77 }),
            "{chk_sb}"
        );
        // Drain any remaining queued events briefly to verify both preload channel messages arrived.
        while let Ok(Some(Ok(WsMsg::Text(raw)))) =
            tokio::time::timeout(std::time::Duration::from_millis(150), ws.next()).await
        {
            if let Ok(v) = serde_json::from_str::<Value>(&raw)
                && v.get("type").and_then(Value::as_str) == Some("event")
            {
                evs.push(v);
            }
        }
        let pre_ev = evs
            .iter()
            .find(|e| e["method"] == "script.message" && e["params"]["channel"] == "pre-ch")
            .unwrap_or_else(|| panic!("missing pre-ch script.message in {evs:?}"));
        let pre_pairs = pre_ev["params"]["data"]["value"].as_array().unwrap();
        assert!(pre_pairs.contains(&json!(["cdp", { "type": "string", "value": "undefined" }])));
        assert!(pre_pairs.contains(&json!(["ok", { "type": "boolean", "value": true }])));

        let sb_ev = evs
            .iter()
            .find(|e| e["method"] == "script.message" && e["params"]["channel"] == "sb-pre-ch")
            .unwrap_or_else(|| panic!("missing sb-pre-ch script.message in {evs:?}"));
        let sb_pairs = sb_ev["params"]["data"]["value"].as_array().unwrap();
        assert!(sb_pairs.contains(&json!(["sbCdp", { "type": "string", "value": "undefined" }])));

        // Remove all preload scripts; second remove must return `no such script`.
        for (i, sc_id) in [&script_ch_id, &script_sb_id, &script_evil_id]
            .iter()
            .enumerate()
        {
            let rem = send_cmd(
                &mut ws,
                20 + i as u64,
                "script.removePreloadScript",
                json!({ "script": sc_id }),
            )
            .await;
            assert_eq!(rem["type"], "success", "{rem}");
        }
        let rem_again = send_cmd(
            &mut ws,
            25,
            "script.removePreloadScript",
            json!({ "script": script_ch_id }),
        )
        .await;
        assert_eq!(rem_again["type"], "error", "{rem_again}");
        assert_eq!(rem_again["error"], "no such script");

        // Navigate again: removed preloads must NOT run on /p2.
        let nav2 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/session/{sid}/url"))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "url": url2 }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(nav2.status(), StatusCode::OK);

        let after = send_cmd(
            &mut ws,
            26,
            "script.evaluate",
            json!({
                "expression": "typeof window.__preloaded",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(
            after["result"]["result"],
            json!({ "type": "string", "value": "undefined" }),
            "{after}"
        );

        let _ = ws.close(None).await;
        let _ = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/session/{sid}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        server.abort();
    }
}
