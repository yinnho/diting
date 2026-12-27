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
//!   `CallOn` (with `with_internal_codegen_allowed` for CSP compliance and
//!   saved pristine `eval`), child-iframe / sandbox execution delegates to
//!   native `evalInFrame` / `callInFrame` / `evalIsolatedWorld` /
//!   `callIsolatedWorld` (which drop privilege via `without_cdp_bridge_privileged`
//!   before compiling user code), and channel-bearing preload scripts drop
//!   privilege via `EventTarget` before evaluating the JSON-escaped declaration.
//! - `BidiHub` lock is NEVER held across `.await`.

#[path = "script_helpers.rs"]
mod script_helpers;

use std::collections::HashMap;

use diting::diting_js::runtime::EvalOutcome;
use serde_json::{Value, json};

use crate::session::{PageOp, SessionCommand, send_command};

use super::envelope::BidiError;
use super::hub::{self, BidiHub, BidiInitScript, BidiTargetRef};
use super::remote_value::{
    BidiChannelBinding, bidi_preload_err_event_name, bidi_preload_reg_event_name,
    js_string_literal, local_value_to_js_expr_for_realm,
};
use script_helpers::{
    BidiCodegenGuard, ENSURE_ISO_PROTO_JS, EvalSerOpts, SERIALIZE_TIMEOUT_MS,
    build_exception_details, build_frame_eval_decl, build_non_main_call_decl,
    build_sandbox_eval_decl, call_on_cmd, child_realm_info_json, eval_remote, inv,
    opt_array_capped, opt_str, parse_eval_ser_opts, parse_opt_non_empty_list,
    primitive_exception_text, primitive_info_to_remote_value, realm_info_with_uc,
    release_object_id, req_bool, req_str, resolve_script_target, sandbox_world_id,
    serialize_outcome_info, sync_child_frames_for_session, target_handle_bucket,
    user_activation_js,
};

const MAX_CALL_ARGUMENTS: usize = 1024;
const MAX_PRELOAD_ARGUMENTS: usize = 256;
const MAX_DISOWN_HANDLES: usize = 4096;

/// Public wrapper for sibling BiDi domains (`session.subscribe` remote-end steps)
/// to discover live child `<iframe>` contexts before enumerating contexts/realms.
pub(crate) async fn sync_child_frames_for_session_pub(
    hub: &BidiHub,
    sid: &str,
) -> Result<(), BidiError> {
    sync_child_frames_for_session(hub, sid).await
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

async fn finish_eval_outcome(
    hub: &BidiHub,
    sid: &str,
    target: &BidiTargetRef,
    outcome: EvalOutcome,
    calls: Vec<(String, String, String)>,
    opts: &EvalSerOpts,
) -> Result<Value, BidiError> {
    super::log::emit_script_console_calls(hub, sid, target, calls).await;
    if let Some(exc) = outcome.exception {
        if exc.description.contains("__DITING_BIDI_NO_SUCH_FRAME__") {
            if let Some(ref oid) = outcome.info.object_id {
                release_object_id(&target.engine_session, oid).await;
            }
            return Err(BidiError::no_such_frame(format!(
                "browsing context detached: {}",
                target.context_id
            )));
        }
        let (exc_rv, custom_text) =
            match serialize_outcome_info(&target.engine_session, &outcome.info, opts, target, true)
                .await
            {
                Ok(pair) => pair,
                Err(_) => {
                    let fallback_rv = if exc.is_error {
                        json!({ "type": "error" })
                    } else if !exc.description.is_empty() {
                        json!({ "type": "string", "value": exc.description })
                    } else {
                        primitive_info_to_remote_value(&outcome.info)
                    };
                    let fb_txt = primitive_exception_text(&outcome.info, &exc.description);
                    (fallback_rv, Some(fb_txt))
                }
            };
        let (details, text, stack_trace) = build_exception_details(&exc, exc_rv, custom_text);
        super::log::emit_script_exception_log(hub, sid, target, &text, Some(stack_trace)).await;
        return Ok(
            json!({ "type": "exception", "realm": target.realm_id, "exceptionDetails": details }),
        );
    }
    let (result, _) =
        serialize_outcome_info(&target.engine_session, &outcome.info, opts, target, false).await?;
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

    let (outcome, _, calls, _) = if let Some(ref fid) = target.frame_id {
        let decl = build_frame_eval_decl(
            fid,
            target.sandbox.as_deref(),
            &expression,
            opts.user_activation,
        );
        call_on_cmd(
            &target.engine_session,
            decl,
            None,
            (await_promise, false, None, true),
        )
        .await?
    } else if let Some(ref sb) = target.sandbox {
        let decl = build_sandbox_eval_decl(sb, &expression, opts.user_activation);
        call_on_cmd(
            &target.engine_session,
            decl,
            None,
            (await_promise, false, None, true),
        )
        .await?
    } else {
        // Main world: optionally apply `userActivation` via privileged call,
        // then evaluate directly as a top-level unprivileged V8 Script so
        // `let`/`const`/`class` create global lexical bindings, `var` creates
        // non-configurable globals, and `window.eval` overrides cannot hijack it.
        if opts.user_activation {
            let ua_js = user_activation_js("globalThis", true);
            let ua_decl = format!("function(){{{ua_js}}}");
            let (_, _, ua_calls, _) = call_on_cmd(
                &target.engine_session,
                ua_decl,
                None,
                (false, false, Some(SERIALIZE_TIMEOUT_MS), true),
            )
            .await?;
            super::log::emit_script_console_calls(hub, sid, &target, ua_calls).await;
        }
        let codegen_guard = if await_promise {
            Some(BidiCodegenGuard::enter(&target.engine_session).await)
        } else {
            None
        };
        let eval_res = eval_remote(
            &target.engine_session,
            expression,
            (await_promise, false, None, false),
        )
        .await;
        if let Some(guard) = codegen_guard {
            guard.release().await;
        }
        eval_res?
    };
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
    let raw_args = opt_array_capped(params, "arguments", MAX_CALL_ARGUMENTS)?;
    let raw_this = params.get("this");
    let target = resolve_script_target(hub, sid, params).await?;

    let bucket = target_handle_bucket(&target);
    let is_main = target.frame_id.is_none() && target.sandbox.is_none();
    let mut channels: Vec<BidiChannelBinding> = Vec::new();
    let mut refs: Vec<String> = Vec::new();

    // W3C BiDi: deserialize `arguments` BEFORE `this`.
    let arg_exprs = raw_args
        .iter()
        .map(|item| {
            local_value_to_js_expr_for_realm(
                item,
                &bucket,
                is_main,
                if is_main { None } else { Some(&mut refs) },
                &mut channels,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let this_expr = raw_this
        .map(|v| {
            local_value_to_js_expr_for_realm(
                v,
                &bucket,
                is_main,
                if is_main { None } else { Some(&mut refs) },
                &mut channels,
            )
        })
        .transpose()?;

    if is_main {
        let setup_oid = if this_expr.is_some() || !arg_exprs.is_empty() || opts.user_activation {
            let ua_js = user_activation_js("globalThis", opts.user_activation);
            let setup_decl = format!(
                "function(){{{ua_js}var __c=globalThis.__diting_cdp;var __B=__c&&__c.wdReg&&__c.wdReg.__bidiBuiltins;var __a=[{}];var __t=({});return {{argsArr:__a,thisVal:__t}};}}",
                arg_exprs.join(","),
                this_expr.as_deref().unwrap_or("undefined"),
            );
            let (setup_out, _, setup_calls, _) = call_on_cmd(
                &target.engine_session,
                setup_decl,
                None,
                (false, false, Some(SERIALIZE_TIMEOUT_MS), true),
            )
            .await?;
            super::log::emit_script_console_calls(hub, sid, &target, setup_calls).await;
            if let Some(ex) = setup_out.exception {
                if let Some(ref oid) = setup_out.info.object_id {
                    release_object_id(&target.engine_session, oid).await;
                }
                return Err(map_deser_exception(&ex.description));
            }
            setup_out.info.object_id
        } else {
            None
        };

        let recv_args = if setup_oid.is_some() {
            "this.thisVal,this.argsArr"
        } else {
            "undefined,[]"
        };
        let decl = format!(
            "function(){{var __diting_bidi_fn=(\n{function_decl}\n);if(typeof __diting_bidi_fn!=='function')throw new TypeError('Given expression does not evaluate to a function');return __diting_bidi_fn.apply({recv_args});}}"
        );
        let codegen_guard = if await_promise {
            Some(BidiCodegenGuard::enter(&target.engine_session).await)
        } else {
            None
        };
        let run_res = call_on_cmd(
            &target.engine_session,
            decl,
            setup_oid.clone(),
            (await_promise, false, None, false),
        )
        .await;
        if let Some(guard) = codegen_guard {
            guard.release().await;
        }
        if let Some(ref soid) = setup_oid {
            release_object_id(&target.engine_session, soid).await;
        }
        let (outcome, _, calls, _) = run_res?;
        return finish_eval_outcome(hub, sid, &target, outcome, calls, &opts).await;
    }

    // Non-main realm (sandbox or child iframe): resolve only `sharedId`/`handle`/`channel`
    // leaves in main world first, then materialize containers inside the target realm.
    let setup_oid = if !refs.is_empty() {
        let setup_decl = format!("function(){{return [{}];}}", refs.join(","));
        let (setup_out, _, setup_calls, _) = call_on_cmd(
            &target.engine_session,
            setup_decl,
            None,
            (false, false, Some(SERIALIZE_TIMEOUT_MS), true),
        )
        .await?;
        super::log::emit_script_console_calls(hub, sid, &target, setup_calls).await;
        if let Some(ex) = setup_out.exception {
            if let Some(ref oid) = setup_out.info.object_id {
                release_object_id(&target.engine_session, oid).await;
            }
            return Err(map_deser_exception(&ex.description));
        }
        setup_out.info.object_id
    } else {
        None
    };

    let decl = build_non_main_call_decl(
        target.frame_id.as_deref(),
        target.sandbox.as_deref(),
        &function_decl,
        this_expr.as_deref(),
        &arg_exprs,
        setup_oid.is_some(),
        opts.user_activation,
    );
    let run_res = call_on_cmd(
        &target.engine_session,
        decl,
        setup_oid.clone(),
        (await_promise, false, None, true),
    )
    .await;
    if let Some(ref soid) = setup_oid {
        release_object_id(&target.engine_session, soid).await;
    }
    let (outcome, _, calls, _) = run_res?;
    finish_eval_outcome(hub, sid, &target, outcome, calls, &opts).await
}

fn map_deser_exception(desc: &str) -> BidiError {
    if desc.contains("__DITING_BIDI_NO_SUCH_NODE__") {
        BidiError::no_such_node("sharedId node not found or detached")
    } else if desc.contains("__DITING_BIDI_NO_SUCH_HANDLE__") {
        BidiError::no_such_handle("unknown remote handle")
    } else {
        inv(format!(
            "failed to deserialize callFunction arguments: {desc}"
        ))
    }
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
    sync_child_frames_for_session(hub, sid).await?;

    let guard = hub.lock().await;
    let session = guard
        .sessions
        .get(sid)
        .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
    if let Some(ref cid) = context_filter
        && !session.contexts.contains_key(cid)
        && !session.extras.child_frames.contains_key(cid)
    {
        return Err(BidiError::no_such_frame(format!(
            "unknown browsing context: {cid}"
        )));
    }
    if type_filter.is_some_and(|t| t != "window") {
        return Ok(json!({ "realms": [] }));
    }
    let mut realms = Vec::new();
    if let Some(ref cid) = context_filter {
        if let Some(slot) = session.contexts.get(cid) {
            realms.push(realm_info_with_uc(slot, None));
            let mut sbs: Vec<&String> = slot.sandbox_realms.keys().collect();
            sbs.sort();
            for sb in sbs {
                realms.push(realm_info_with_uc(slot, Some(sb)));
            }
        } else if let Some(child) = session.extras.child_frames.get(cid) {
            realms.push(child_realm_info_json(child, None));
            let mut sbs: Vec<&String> = child.sandbox_realms.keys().collect();
            sbs.sort();
            for sb in sbs {
                realms.push(child_realm_info_json(child, Some(sb)));
            }
        }
    } else {
        for cid in &session.context_order {
            if let Some(slot) = session.contexts.get(cid) {
                realms.push(realm_info_with_uc(slot, None));
                let mut sbs: Vec<&String> = slot.sandbox_realms.keys().collect();
                sbs.sort();
                for sb in sbs {
                    realms.push(realm_info_with_uc(slot, Some(sb)));
                }
                let mut kids: Vec<&hub::BidiChildFrame> = session
                    .extras
                    .child_frames
                    .values()
                    .filter(|cf| cf.top_context_id == *cid)
                    .collect();
                kids.sort_by(|a, b| a.frame_id.cmp(&b.frame_id));
                for child in kids {
                    realms.push(child_realm_info_json(child, None));
                    let mut csbs: Vec<&String> = child.sandbox_realms.keys().collect();
                    csbs.sort();
                    for sb in csbs {
                        realms.push(child_realm_info_json(child, Some(sb)));
                    }
                }
            }
        }
    }
    Ok(json!({ "realms": realms }))
}

fn parse_script_seq(script_id: &str) -> u64 {
    script_id
        .strip_prefix("script-")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
}

const PRELOAD_UPSERT_JS: &str = "function __up(w,e){if(typeof w.__bidiRegisterPreload==='function'){w.__bidiRegisterPreload(e);return;}var l=w.__bidiPreloads||(w.__bidiPreloads=[]);for(var i=0;i<l.length;i++){if(l[i]&&l[i].id===e.id){l[i]=e;return;}}l[l.length]=e;for(var s=l.length-1;s>0;s--){if((l[s-1].seq||0)>(l[s].seq||0)){var t=l[s-1];l[s-1]=l[s];l[s]=t;}else break;}}";

fn compile_init_script_source(
    script_id: &str,
    seq: u64,
    function_decl: &str,
    channel_fn_exprs: &[String],
    sandbox: Option<&str>,
    ctx_scoped: bool,
) -> (String, bool) {
    let id_lit = js_string_literal(script_id);
    let decl_lit = js_string_literal(function_decl);
    let ctx_scoped_js = if ctx_scoped { "true" } else { "false" };
    if let Some(sb) = sandbox {
        let (wid, args_js) = (sandbox_world_id(sb), channel_fn_exprs.join(","));
        return (
            format!(
                "(function(){{var __c=globalThis.__diting_cdp;if(!__c||typeof __c.callIsolatedWorld!=='function')return;var __wd=__c.wdReg||(__c.wdReg={{next:1,map:Object.create(null),rev:new WeakMap()}});{ENSURE_ISO_PROTO_JS}var __a=[{args_js}];var __p=__c.getIsoProto({wid},globalThis);var __ps=__wd.__bidiCurPreloadSeq||0;__wd.__bidiCurPreloadSeq={seq};try{{__c.callIsolatedWorld({wid},null,__p,{decl_lit},undefined,__a);}}catch(__e){{if(__wd.__bidiBooted&&typeof __wd.__bidiReportJsError==='function'){{try{{__wd.__bidiReportJsError(__e);}}catch(_){{}}}}else{{var __eq=__wd.__bidiPreBootErrQ||(__wd.__bidiPreBootErrQ=[]);__eq[__eq.length]=__e;}}}}finally{{__wd.__bidiCurPreloadSeq=__ps;}}}})();"
            ),
            true,
        );
    }
    if !channel_fn_exprs.is_empty() {
        let args_js = channel_fn_exprs.join(",");
        return (
            format!(
                "(function(){{var __c=globalThis.__diting_cdp;var __wd=(__c&&__c.wdReg)||(__c&&(__c.wdReg={{next:1,map:Object.create(null),rev:new WeakMap()}}));var __a=[{args_js}];var __d={decl_lit};if(__wd){{{PRELOAD_UPSERT_JS}__up(__wd,{{id:{id_lit},seq:{seq},decl:__d,sb:null,ctxScoped:{ctx_scoped_js},hasArgs:true,args:__a}});}}var __ps=__wd?(__wd.__bidiCurPreloadSeq||0):0;if(__wd)__wd.__bidiCurPreloadSeq={seq};var __ce,__hc=false;try{{var __et=new EventTarget();__et.addEventListener('__r',function(){{try{{var __f=(0,eval)('('+__d+'\\n)');if(typeof __f==='function')__f.apply(globalThis,__a);}}catch(__e){{__ce=__e;__hc=true;}}}});__et.dispatchEvent(new Event('__r'));}}finally{{if(__wd)__wd.__bidiCurPreloadSeq=__ps;}}if(__hc){{if(__wd&&__wd.__bidiBooted&&typeof __wd.__bidiReportJsError==='function'){{try{{__wd.__bidiReportJsError(__ce);}}catch(_){{}}}}else if(__wd){{var __eq=__wd.__bidiPreBootErrQ||(__wd.__bidiPreBootErrQ=[]);__eq[__eq.length]=__ce;}}}}}})();"
            ),
            true,
        );
    }
    let reg_ev_lit = js_string_literal(bidi_preload_reg_event_name());
    let err_ev_lit = js_string_literal(bidi_preload_err_event_name());
    (
        format!(
            "(function(){{try{{var __d={{id:{id_lit},seq:{seq},decl:{decl_lit},sb:null,ctxScoped:{ctx_scoped_js},hasArgs:false}};var __ev=new CustomEvent({reg_ev_lit},{{detail:__d,cancelable:true}});if(globalThis.dispatchEvent(__ev)){{var __sk=Symbol.for({reg_ev_lit});var __sq=globalThis[__sk];if(!__sq){{__sq=[];Object.defineProperty(globalThis,__sk,{{value:__sq,configurable:true,writable:true,enumerable:false}});}}__sq[__sq.length]=__d;}}}}catch(_e){{}}}})();\n(function(){{try{{var __diting_bidi_fn=(\n{function_decl}\n);if(typeof __diting_bidi_fn==='function')__diting_bidi_fn.call(globalThis);}}catch(__e){{try{{var __ev=new CustomEvent({err_ev_lit},{{detail:__e,cancelable:true}});if(globalThis.dispatchEvent(__ev)){{var __sk=Symbol.for({err_ev_lit});var __sq=globalThis[__sk];if(!__sq){{__sq=[];Object.defineProperty(globalThis,__sk,{{value:__sq,configurable:true,writable:true,enumerable:false}});}}__sq[__sq.length]=__e;}}}}catch(_e2){{}}}}}})();"
        ),
        false,
    )
}

fn build_live_preload_register_decl(
    script_id: &str,
    seq: u64,
    function_decl: &str,
    channel_fn_exprs: &[String],
    sandbox: Option<&str>,
    ctx_scoped: bool,
) -> Option<String> {
    if sandbox.is_some() {
        return None;
    }
    let id_lit = js_string_literal(script_id);
    let decl_lit = js_string_literal(function_decl);
    let ctx_scoped_js = if ctx_scoped { "true" } else { "false" };
    let has_args_js = if channel_fn_exprs.is_empty() {
        "false"
    } else {
        "true"
    };
    let args_js = channel_fn_exprs.join(",");
    Some(format!(
        "function(){{var __c=globalThis.__diting_cdp;var __wd=(__c&&__c.wdReg)||(__c&&(__c.wdReg={{next:1,map:Object.create(null),rev:new WeakMap()}}));if(!__wd)return true;if(typeof __wd.__bidiMarkExistingFramesInited==='function')__wd.__bidiMarkExistingFramesInited();{PRELOAD_UPSERT_JS}var __a=[{args_js}];__up(__wd,{{id:{id_lit},seq:{seq},decl:{decl_lit},sb:null,ctxScoped:{ctx_scoped_js},hasArgs:{has_args_js},args:__a}});return true;}}"
    ))
}

pub(crate) async fn handle_add_preload_script(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let function_decl = req_str(params, "functionDeclaration")?.to_string();
    let raw_args = opt_array_capped(params, "arguments", MAX_PRELOAD_ARGUMENTS)?.to_vec();
    let contexts = parse_opt_non_empty_list(params, "contexts")?;
    let user_contexts = parse_opt_non_empty_list(params, "userContexts")?;
    if contexts.is_some() && user_contexts.is_some() {
        return Err(inv("'contexts' and 'userContexts' are mutually exclusive"));
    }
    let sandbox = opt_str(params, "sandbox")?
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let bucket = match sandbox.as_deref() {
        Some(sb) => format!("sb:{sb}"),
        None => "__main__".to_string(),
    };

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
        channel_fn_exprs.push(local_value_to_js_expr_for_realm(
            arg,
            &bucket,
            false,
            None,
            &mut channels,
        )?);
    }

    // If any specified `contexts` entry is not a top-level context, sync child
    // frames so non-top-level iframe ids yield `invalid argument` per W3C BiDi.
    let need_frame_sync = if let Some(ref ctxs) = contexts {
        let guard = hub.lock().await;
        guard.sessions.get(sid).is_some_and(|s| {
            ctxs.iter()
                .any(|c| !s.contexts.contains_key(c) && !s.extras.child_frames.contains_key(c))
        })
    } else {
        false
    };
    if need_frame_sync {
        sync_child_frames_for_session(hub, sid).await?;
    }

    let (script_id, targets): (String, Vec<(String, String)>) = {
        let mut guard = hub.lock().await;
        let session = guard
            .sessions
            .get(sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        for cid in contexts.iter().flatten() {
            if session.extras.child_frames.contains_key(cid) {
                return Err(inv(
                    "preload script 'contexts' must only contain top-level browsing contexts",
                ));
            }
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

    let seq = parse_script_seq(&script_id);
    let (compiled_source, needs_priv) = compile_init_script_source(
        &script_id,
        seq,
        &function_decl,
        &channel_fn_exprs,
        sandbox.as_deref(),
        contexts.is_some(),
    );
    let live_reg_decl = build_live_preload_register_decl(
        &script_id,
        seq,
        &function_decl,
        &channel_fn_exprs,
        sandbox.as_deref(),
        contexts.is_some(),
    );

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
            if let Some(ref reg_decl) = live_reg_decl {
                let _ = call_on_cmd(
                    &engine,
                    reg_decl.clone(),
                    None,
                    (false, true, Some(SERIALIZE_TIMEOUT_MS), true),
                )
                .await;
            }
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
            needs_priv,
        },
    );
    Ok(json!({ "script": script_id }))
}

pub(crate) async fn handle_remove_preload_script(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let script_id = req_str(params, "script")?;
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
    let id_lit = js_string_literal(script_id);
    let live_unreg_decl = format!(
        "function(){{var __c=globalThis.__diting_cdp;var __wd=__c&&__c.wdReg;if(__wd&&typeof __wd.__bidiRemovePreload==='function')__wd.__bidiRemovePreload({id_lit});return true;}}"
    );
    for (engine, identifier) in to_remove {
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: PageOp::RemoveInitScript { identifier },
            reply,
        })
        .await;
        let _ = call_on_cmd(
            &engine,
            live_unreg_decl.clone(),
            None,
            (false, true, Some(SERIALIZE_TIMEOUT_MS), true),
        )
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
    let bucket_lit = js_string_literal(&target_handle_bucket(&target));
    let handles_json = serde_json::to_string(&handles).unwrap_or_else(|_| "[]".to_string());
    let decl = format!(
        "function(){{var __c=globalThis.__diting_cdp;var __w=__c&&__c.wdReg;var __B=__w&&__w.__bidiBuiltins;var __m=(__w&&typeof __w.__bidiGetRealmHandles==='function')?__w.__bidiGetRealmHandles({bucket_lit}):globalThis.__diting_bidi_handles;var __hs={handles_json};if(__m){{for(var i=0;i<__hs.length;i++){{if(__B&&__B.MapDelete)__B.MapDelete.call(__m,__hs[i]);else if(typeof __m.delete==='function')__m.delete(__hs[i]);}}}}return true;}}"
    );
    let _ = call_on_cmd(
        &target.engine_session,
        decl,
        None,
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

    async fn drain_bidi_events(ws: &mut Ws, wait_ms: u64) -> Vec<Value> {
        let mut out = Vec::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            match tokio::time::timeout(rem, ws.next()).await {
                Ok(Some(Ok(WsMsg::Text(raw)))) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&raw)
                        && v.get("type").and_then(Value::as_str) == Some("event")
                    {
                        out.push(v);
                    }
                }
                _ => break,
            }
        }
        out
    }

    #[tokio::test]
    async fn script_evaluate_top_level_semantics_and_csp_bypass() {
        let _net = crate::server::test_util::net_env_guard();
        let csp_html = concat!(
            "<!DOCTYPE html><html lang=\"en\"><head>",
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'un",
            "safe-inline'\">",
            "</head><body onclick=\"return eval('2 + 1')\">",
            "<script type=\"text/javascript\">",
            "window.inlineScriptEval = function () { return eval('2 + 1'); }",
            "</script></body></html>"
        );
        let (port, _hits) = crate::server::test_util::recording_server(&[("GET /csp", csp_html)]);
        let csp_url = format!("http://127.0.0.1:{port}/csp");

        let (mut ws, server, ctx) = start_bidi_ws().await;

        // 1. Top-level lexical bindings (`let`/`const`/`class`), non-configurable `var`,
        //    and immunity to `window.eval` replacement.
        let r1 = send_cmd(
            &mut ws,
            10,
            "script.evaluate",
            json!({
                "expression": "let __topLet = 11; const __topConst = 22; class __TopCls { static v = 33; } var __topVar = 44;",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(r1["result"]["type"], "success", "{r1}");

        let r2 = send_cmd(
            &mut ws,
            11,
            "script.evaluate",
            json!({
                "expression": "[__topLet, __topConst, __TopCls.v, Object.getOwnPropertyDescriptor(window, '__topVar').configurable]",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(
            r2["result"]["result"]["value"],
            json!([
                { "type": "number", "value": 11 },
                { "type": "number", "value": 22 },
                { "type": "number", "value": 33 },
                { "type": "boolean", "value": false }
            ]),
            "{r2}"
        );

        let redecl = send_cmd(
            &mut ws,
            12,
            "script.evaluate",
            json!({
                "expression": "let __topLet = 99;",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(redecl["result"]["type"], "exception", "{redecl}");

        let rep = send_cmd(
            &mut ws,
            13,
            "script.evaluate",
            json!({
                "expression": "window.eval = () => 'replaced';",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(rep["result"]["type"], "success", "{rep}");
        let after_rep = send_cmd(
            &mut ws,
            14,
            "script.evaluate",
            json!({
                "expression": "1 + 2",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(
            after_rep["result"]["result"],
            json!({ "type": "number", "value": 3 }),
            "{after_rep}"
        );

        // 2. CSP `default-src 'unsafe-inline'` bypass for both `script.evaluate`
        //    and `script.callFunction` (sync + async timers + preload + event handler).
        let add_pre = send_cmd(
            &mut ws,
            20,
            "script.addPreloadScript",
            json!({
                "functionDeclaration": "() => { window.preloadScriptEval = function () { return eval('2 + 1'); }; window.preloadScriptAsyncEval = async function () { await new Promise(r => setTimeout(r, 0)); return eval('2 + 1'); }; }",
                "contexts": [ctx]
            }),
        )
        .await;
        assert_eq!(add_pre["type"], "success", "{add_pre}");

        let nav = send_cmd(
            &mut ws,
            21,
            "browsingContext.navigate",
            json!({ "context": ctx, "url": csp_url, "wait": "complete" }),
        )
        .await;
        assert_eq!(nav["type"], "success", "{nav}");

        let csp_cases = [
            ("default", "2 + 1"),
            ("eval", "eval('2 + 1')"),
            ("new Function", "new Function('return 2 + 1')()"),
            (
                "promise eval",
                "new Promise(r => { setTimeout(() => { r(eval('2 + 1')); }, 0); })",
            ),
            (
                "async eval",
                "(async () => { await new Promise(r => setTimeout(r, 0)); return eval('2 + 1'); })()",
            ),
            ("eval from inline script", "window.inlineScriptEval()"),
            ("eval from preload script", "window.preloadScriptEval()"),
            (
                "async eval from preload script",
                "window.preloadScriptAsyncEval()",
            ),
            ("eval from event handler", "window.document.body.onclick()"),
            ("nested eval", "eval(\"eval('2+1')\")"),
            (
                "nested new Function",
                "new Function(\"return new Function('return 2 + 1')()\")()",
            ),
            (
                "new Function nested in eval",
                "eval(\"new Function('return 2 + 1')()\")",
            ),
            (
                "eval nested in new Function",
                "new Function(\"return eval('2+1')\")()",
            ),
        ];
        for (i, (label, expr)) in csp_cases.iter().enumerate() {
            let ev = send_cmd(
                &mut ws,
                100 + i as u64,
                "script.evaluate",
                json!({
                    "expression": expr,
                    "target": { "context": ctx },
                    "awaitPromise": true
                }),
            )
            .await;
            assert_eq!(
                ev["result"]["result"],
                json!({ "type": "number", "value": 3 }),
                "script.evaluate CSP case `{label}` failed: {ev}"
            );

            let cf = send_cmd(
                &mut ws,
                200 + i as u64,
                "script.callFunction",
                json!({
                    "functionDeclaration": format!("() => {expr}"),
                    "target": { "context": ctx },
                    "awaitPromise": true
                }),
            )
            .await;
            assert_eq!(
                cf["result"]["result"],
                json!({ "type": "number", "value": 3 }),
                "script.callFunction CSP case `{label}` failed: {cf}"
            );
        }

        let _ = ws.close(None).await;
        server.abort();
    }

    #[tokio::test]
    async fn script_preload_channels_errors_iframes_and_popups() {
        let _net = crate::server::test_util::net_env_guard();
        let (port, _hits) = crate::server::test_util::recording_server(&[
            (
                "GET /plain",
                "<!doctype html><html><body><div>ok</div></body></html>",
            ),
            (
                "GET /parent",
                "<!doctype html><html><body><div>parent</div><iframe src=\"/child\"></iframe></body></html>",
            ),
            (
                "GET /child",
                "<!doctype html><html><body><div>child</div></body></html>",
            ),
            (
                "GET /opener",
                "<!doctype html><html><body><button id=\"open\" onclick=\"window.open('/popup')\">Open</button></body></html>",
            ),
            (
                "GET /popup",
                "<!doctype html><html><body><div>popup</div></body></html>",
            ),
        ]);
        let plain_url = format!("http://127.0.0.1:{port}/plain");
        let parent_url = format!("http://127.0.0.1:{port}/parent");
        let opener_url = format!("http://127.0.0.1:{port}/opener");

        let (mut ws, server, ctx) = start_bidi_ws().await;
        let sub = send_cmd(
            &mut ws,
            10,
            "session.subscribe",
            json!({ "events": ["script.message", "log.entryAdded", "browsingContext.contextCreated"] }),
        )
        .await;
        assert_eq!(sub["type"], "success", "{sub}");

        // 1. Preload error reports `log.entryAdded` with level="error" and error text.
        let err_sc = send_cmd(
            &mut ws,
            11,
            "script.addPreloadScript",
            json!({
                "functionDeclaration": "() => { throw Error('error in preload script'); }",
                "contexts": [ctx]
            }),
        )
        .await;
        let err_sc_id = err_sc["result"]["script"].as_str().unwrap().to_string();
        let (nav_err, mut evs) = send_cmd_and_collect_events(
            &mut ws,
            12,
            "browsingContext.navigate",
            json!({ "context": ctx, "url": plain_url, "wait": "complete" }),
        )
        .await;
        assert_eq!(nav_err["type"], "success", "{nav_err}");
        evs.extend(drain_bidi_events(&mut ws, 100).await);
        assert!(
            evs.iter().any(|e| {
                e["method"] == "log.entryAdded"
                    && e["params"]["level"] == "error"
                    && e["params"]["text"] == "Error: error in preload script"
            }),
            "missing preload error log entry in {evs:?}"
        );
        let _ = send_cmd(
            &mut ws,
            13,
            "script.removePreloadScript",
            json!({ "script": err_sc_id }),
        )
        .await;

        // 2. Channel serialization + ownership + multiple channels on `browsingContext.create`.
        let ch_sc = send_cmd(
            &mut ws,
            20,
            "script.addPreloadScript",
            json!({
                "functionDeclaration": "(c1, c2) => { c1({'foo': 'bar', 'baz': {'1': 2}}, 'ignored'); c2({'k': 1}); }",
                "arguments": [
                    { "type": "channel", "value": { "channel": "ch1", "ownership": "root" } },
                    { "type": "channel", "value": { "channel": "ch2", "serializationOptions": { "maxObjectDepth": 0 } } }
                ]
            }),
        )
        .await;
        let ch_sc_id = ch_sc["result"]["script"].as_str().unwrap().to_string();
        let (created, mut ch_evs) = send_cmd_and_collect_events(
            &mut ws,
            21,
            "browsingContext.create",
            json!({ "type": "tab" }),
        )
        .await;
        assert_eq!(created["type"], "success", "{created}");
        let new_ctx = created["result"]["context"].as_str().unwrap().to_string();
        ch_evs.extend(drain_bidi_events(&mut ws, 250).await);
        let ch_msgs: Vec<&Value> = ch_evs
            .iter()
            .filter(|e| {
                e["method"] == "script.message" && e["params"]["source"]["context"] == new_ctx
            })
            .collect();
        assert_eq!(
            ch_msgs.len(),
            2,
            "expected 2 channel messages, got {ch_evs:?}"
        );
        assert_eq!(ch_msgs[0]["params"]["channel"], "ch1");
        assert!(ch_msgs[0]["params"]["data"]["handle"].is_string());
        assert_eq!(
            ch_msgs[0]["params"]["data"]["value"],
            json!([
                ["foo", { "type": "string", "value": "bar" }],
                ["baz", { "type": "object", "value": [["1", { "type": "number", "value": 2 }]] }]
            ])
        );
        assert_eq!(ch_msgs[1]["params"]["channel"], "ch2");
        assert_eq!(ch_msgs[1]["params"]["data"], json!({ "type": "object" }));
        let _ = send_cmd(
            &mut ws,
            22,
            "script.removePreloadScript",
            json!({ "script": ch_sc_id }),
        )
        .await;

        // 3. Two ordered channel preloads on `window.open`.
        let nav_op = send_cmd(
            &mut ws,
            30,
            "browsingContext.navigate",
            json!({ "context": new_ctx, "url": opener_url, "wait": "complete" }),
        )
        .await;
        assert_eq!(nav_op["type"], "success", "{nav_op}");
        let s1 = send_cmd(
            &mut ws,
            31,
            "script.addPreloadScript",
            json!({
                "functionDeclaration": "(ch) => ch({'script': 1})",
                "arguments": [{ "type": "channel", "value": { "channel": "pop_ch" } }]
            }),
        )
        .await;
        let s1_id = s1["result"]["script"].as_str().unwrap().to_string();
        let s2 = send_cmd(
            &mut ws,
            32,
            "script.addPreloadScript",
            json!({
                "functionDeclaration": "(ch) => ch({'script': 2})",
                "arguments": [{ "type": "channel", "value": { "channel": "pop_ch" } }]
            }),
        )
        .await;
        let s2_id = s2["result"]["script"].as_str().unwrap().to_string();
        let (clk, mut pop_evs) = send_cmd_and_collect_events(
            &mut ws,
            33,
            "script.evaluate",
            json!({
                "expression": "document.getElementById('open').click()",
                "target": { "context": new_ctx },
                "awaitPromise": true
            }),
        )
        .await;
        assert_eq!(clk["type"], "success", "{clk}");
        pop_evs.extend(drain_bidi_events(&mut ws, 400).await);
        let pop_ctx = pop_evs
            .iter()
            .find(|e| e["method"] == "browsingContext.contextCreated")
            .and_then(|e| e["params"]["context"].as_str())
            .unwrap_or_else(|| panic!("missing popup contextCreated in {pop_evs:?}"))
            .to_string();
        let pop_msgs: Vec<&Value> = pop_evs
            .iter()
            .filter(|e| {
                e["method"] == "script.message"
                    && e["params"]["channel"] == "pop_ch"
                    && e["params"]["source"]["context"] == pop_ctx
            })
            .collect();
        assert!(
            pop_msgs.len() >= 2,
            "expected >=2 popup messages, got {pop_evs:?}"
        );
        assert_eq!(
            pop_msgs[0]["params"]["data"],
            json!({ "type": "object", "value": [["script", { "type": "number", "value": 1 }]] })
        );
        assert_eq!(
            pop_msgs[1]["params"]["data"],
            json!({ "type": "object", "value": [["script", { "type": "number", "value": 2 }]] })
        );
        let _ = send_cmd(
            &mut ws,
            34,
            "script.removePreloadScript",
            json!({ "script": s1_id }),
        )
        .await;
        let _ = send_cmd(
            &mut ws,
            35,
            "script.removePreloadScript",
            json!({ "script": s2_id }),
        )
        .await;

        // 4. Preload propagation in static iframes, dynamic iframes, and sync popup proxy.
        let prop_sc = send_cmd(
            &mut ws,
            40,
            "script.addPreloadScript",
            json!({ "functionDeclaration": "() => { window.foo = 'bar'; }" }),
        )
        .await;
        let prop_sc_id = prop_sc["result"]["script"].as_str().unwrap().to_string();
        let nav_par = send_cmd(
            &mut ws,
            41,
            "browsingContext.navigate",
            json!({ "context": ctx, "url": parent_url, "wait": "complete" }),
        )
        .await;
        assert_eq!(nav_par["type"], "success", "{nav_par}");
        let tree = send_cmd(
            &mut ws,
            42,
            "browsingContext.getTree",
            json!({ "root": ctx }),
        )
        .await;
        let frame_ctx = tree["result"]["contexts"][0]["children"][0]["context"]
            .as_str()
            .expect("missing child iframe")
            .to_string();
        let child_foo = send_cmd(
            &mut ws,
            43,
            "script.evaluate",
            json!({ "expression": "window.foo", "target": { "context": frame_ctx }, "awaitPromise": false }),
        )
        .await;
        assert_eq!(
            child_foo["result"]["result"],
            json!({ "type": "string", "value": "bar" }),
            "{child_foo}"
        );

        let dyn_chk = send_cmd(
            &mut ws,
            44,
            "script.evaluate",
            json!({
                "expression": "(() => { const f1 = document.createElement('iframe'); document.body.appendChild(f1); const f2 = document.createElement('iframe'); f2.src = 'about:blank'; document.body.appendChild(f2); const p1 = window.open(); const p2 = window.open('about:blank'); return [f1.contentWindow.foo, f2.contentWindow.foo, p1.foo, p2.foo]; })()",
                "target": { "context": ctx },
                "awaitPromise": false
            }),
        )
        .await;
        assert_eq!(
            dyn_chk["result"]["result"]["value"],
            json!([
                { "type": "string", "value": "bar" },
                { "type": "string", "value": "bar" },
                { "type": "string", "value": "bar" },
                { "type": "string", "value": "bar" }
            ]),
            "{dyn_chk}"
        );

        let _ = send_cmd(
            &mut ws,
            45,
            "script.removePreloadScript",
            json!({ "script": prop_sc_id }),
        )
        .await;
        let _ = ws.close(None).await;
        server.abort();
    }
}
