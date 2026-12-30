//! WebDriver BiDi browsing-context & session lifecycle helpers: creation,
//! teardown, resolution (`resolve_context`, `resolve_target`,
//! `resolve_user_context_jar`), init-script installation, and console draining.
//!
//! Lock discipline: `BidiHub` is NEVER held across `.await`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use serde_json::{Value, json};
use tokio::sync::{Notify, watch};

use crate::session::{PageOp, SESSIONS, SessionCommand, close_session_and_wait, send_command};

use super::envelope::BidiError;
use super::hub::{
    BidiChildFrame, BidiContextRef, BidiContextSlot, BidiEngineCancelGuard, BidiHub,
    BidiPendingDialog, BidiPendingFetch, BidiQuotaGuard, BidiSession, BidiTargetRef,
    MAX_BIDI_CONTEXTS_PER_SESSION, MAX_BIDI_TOTAL_CONTEXTS, context_info_json,
    context_info_with_children, emit_and_buffer_log_locked, emit_event_locked, new_context_id,
    new_realm_id, now_millis, realm_info_json,
};
use super::remote_value::{BIDI_CHANNEL_PREFIX, BIDI_EV_PREFIX, bidi_bootstrap_script};

/// Snapshot a browsing context's lock-free handle (`BidiContextRef`).
pub(crate) async fn resolve_context(
    hub: &BidiHub,
    sid: &str,
    context_id: &str,
) -> Result<BidiContextRef, BidiError> {
    let guard = hub.lock().await;
    let session = guard
        .sessions
        .get(sid)
        .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
    let (slot, frame_id, effective_ctx_id, effective_url) =
        if let Some(slot) = session.contexts.get(context_id) {
            (slot, None, slot.context_id.clone(), slot.url.clone())
        } else if let Some(child) = session.extras.child_frames.get(context_id) {
            let slot = session.contexts.get(&child.top_context_id).ok_or_else(|| {
                BidiError::no_such_frame(format!("unknown browsing context: {context_id}"))
            })?;
            (
                slot,
                Some(child.frame_id.clone()),
                child.frame_id.clone(),
                child.url.clone(),
            )
        } else {
            return Err(BidiError::no_such_frame(format!(
                "unknown browsing context: {context_id}"
            )));
        };
    Ok(BidiContextRef {
        context_id: effective_ctx_id,
        top_context_id: slot.context_id.clone(),
        frame_id,
        engine_session: slot.engine_session.clone(),
        user_context: slot.user_context.clone(),
        url: effective_url,
        nav_commit_in_flight: Arc::clone(&slot.nav_commit_in_flight),
        nav_barrier: Arc::clone(&slot.nav_barrier),
        pending_dialog: Arc::clone(&slot.pending_dialog),
    })
}

/// Resolve a W3C BiDi `script.Target` (`{ realm }` or `{ context, sandbox? }`).
pub(crate) async fn resolve_target(
    hub: &BidiHub,
    sid: &str,
    target: &Value,
) -> Result<BidiTargetRef, BidiError> {
    let Some(obj) = target.as_object() else {
        return Err(BidiError::invalid_argument("target must be an object"));
    };
    let mut guard = hub.lock().await;
    let session = guard
        .sessions
        .get_mut(sid)
        .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
    if let Some(realm) = obj.get("realm").and_then(Value::as_str) {
        for slot in session.contexts.values() {
            if slot.realm_id == realm {
                return Ok(BidiTargetRef {
                    context_id: slot.context_id.clone(),
                    top_context_id: slot.context_id.clone(),
                    frame_id: None,
                    engine_session: slot.engine_session.clone(),
                    user_context: slot.user_context.clone(),
                    realm_id: slot.realm_id.clone(),
                    sandbox: None,
                });
            }
            for (sb, rid) in &slot.sandbox_realms {
                if rid == realm {
                    return Ok(BidiTargetRef {
                        context_id: slot.context_id.clone(),
                        top_context_id: slot.context_id.clone(),
                        frame_id: None,
                        engine_session: slot.engine_session.clone(),
                        user_context: slot.user_context.clone(),
                        realm_id: rid.clone(),
                        sandbox: Some(sb.clone()),
                    });
                }
            }
        }
        for child in session.extras.child_frames.values() {
            let Some(slot) = session.contexts.get(&child.top_context_id) else {
                continue;
            };
            if child.realm_id == realm {
                return Ok(BidiTargetRef {
                    context_id: child.frame_id.clone(),
                    top_context_id: slot.context_id.clone(),
                    frame_id: Some(child.frame_id.clone()),
                    engine_session: slot.engine_session.clone(),
                    user_context: slot.user_context.clone(),
                    realm_id: child.realm_id.clone(),
                    sandbox: None,
                });
            }
            for (sb, rid) in &child.sandbox_realms {
                if rid == realm {
                    return Ok(BidiTargetRef {
                        context_id: child.frame_id.clone(),
                        top_context_id: slot.context_id.clone(),
                        frame_id: Some(child.frame_id.clone()),
                        engine_session: slot.engine_session.clone(),
                        user_context: slot.user_context.clone(),
                        realm_id: rid.clone(),
                        sandbox: Some(sb.clone()),
                    });
                }
            }
        }
        return Err(BidiError::no_such_frame(format!("unknown realm: {realm}")));
    }
    let Some(context_id) = obj.get("context").and_then(Value::as_str) else {
        return Err(BidiError::invalid_argument(
            "target must specify 'context' or 'realm'",
        ));
    };
    let sandbox = match obj.get("sandbox") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .ok_or_else(|| BidiError::invalid_argument("sandbox must be a string"))?
                .to_string(),
        ),
    };
    if let Some(slot) = session.contexts.get_mut(context_id) {
        let realm_id = match sandbox.as_deref() {
            Some(sb) if !sb.is_empty() => slot
                .sandbox_realms
                .entry(sb.to_string())
                .or_insert_with(new_realm_id)
                .clone(),
            _ => slot.realm_id.clone(),
        };
        return Ok(BidiTargetRef {
            context_id: slot.context_id.clone(),
            top_context_id: slot.context_id.clone(),
            frame_id: None,
            engine_session: slot.engine_session.clone(),
            user_context: slot.user_context.clone(),
            realm_id,
            sandbox: sandbox.filter(|s| !s.is_empty()),
        });
    }
    let Some(child) = session.extras.child_frames.get_mut(context_id) else {
        return Err(BidiError::no_such_frame(format!(
            "unknown browsing context: {context_id}"
        )));
    };
    let realm_id = match sandbox.as_deref() {
        Some(sb) if !sb.is_empty() => child
            .sandbox_realms
            .entry(sb.to_string())
            .or_insert_with(new_realm_id)
            .clone(),
        _ => child.realm_id.clone(),
    };
    let top_id = child.top_context_id.clone();
    let fid = child.frame_id.clone();
    let slot = session.contexts.get(&top_id).ok_or_else(|| {
        BidiError::no_such_frame(format!("unknown browsing context: {context_id}"))
    })?;
    Ok(BidiTargetRef {
        context_id: fid.clone(),
        top_context_id: slot.context_id.clone(),
        frame_id: Some(fid),
        engine_session: slot.engine_session.clone(),
        user_context: slot.user_context.clone(),
        realm_id,
        sandbox: sandbox.filter(|s| !s.is_empty()),
    })
}

/// Resolve `(user_context_id, CookieJar, optional_engine_session)` for `storage.*`.
pub(crate) async fn resolve_user_context_jar(
    hub: &BidiHub,
    sid: &str,
    user_context: Option<&str>,
    context_id: Option<&str>,
) -> Result<(String, Arc<diting::diting_net::CookieJar>, Option<String>), BidiError> {
    let guard = hub.lock().await;
    let session = guard
        .sessions
        .get(sid)
        .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
    let (uc_id, engine_opt) = if let Some(cid) = context_id {
        let slot = if let Some(s) = session.contexts.get(cid) {
            s
        } else if let Some(child) = session.extras.child_frames.get(cid) {
            session.contexts.get(&child.top_context_id).ok_or_else(|| {
                BidiError::no_such_frame(format!("unknown browsing context: {cid}"))
            })?
        } else {
            return Err(BidiError::no_such_frame(format!(
                "unknown browsing context: {cid}"
            )));
        };
        (slot.user_context.clone(), Some(slot.engine_session.clone()))
    } else {
        let uc = user_context.unwrap_or(&session.default_user_context);
        if !session.user_contexts.contains_key(uc) {
            return Err(BidiError::no_such_user_context(format!(
                "unknown user context: {uc}"
            )));
        }
        let eng = session
            .contexts
            .values()
            .find(|c| c.user_context == uc)
            .map(|c| c.engine_session.clone());
        (uc.to_string(), eng)
    };
    let reg_key = session
        .user_contexts
        .get(&uc_id)
        .ok_or_else(|| BidiError::no_such_user_context(format!("unknown user context: {uc_id}")))?;
    let jar = guard
        .contexts_reg
        .jar(reg_key)
        .ok_or_else(|| BidiError::no_such_user_context(format!("missing jar for {uc_id}")))?;
    Ok((uc_id, jar, engine_opt))
}

/// Install one BiDi preload script on a live engine tab via `PageOp::AddInitScript`.
pub(crate) async fn install_bidi_init_script_on_context(
    engine_session: &str,
    engine_script_id: String,
    source: String,
) -> Result<(), BidiError> {
    send_command(engine_session, |reply| SessionCommand::Page {
        op: PageOp::AddInitScript {
            identifier: engine_script_id,
            source,
            run_immediately: false,
        },
        reply,
    })
    .await
    .map_err(BidiError::from_session_err)
}

/// Immediately release any paused dialog or fetch requests on a context so
/// `close_session_and_wait` never blocks on an engine thread waiting for resolution.
pub(crate) fn unblock_context_pauses(
    pending_fetches: &Arc<StdMutex<HashMap<String, BidiPendingFetch>>>,
    pending_dialog: &Arc<StdMutex<Option<BidiPendingDialog>>>,
) {
    if let Ok(mut dlg) = pending_dialog.lock()
        && let Some(p) = dlg.take()
    {
        let _ = p.resolver.send((false, None));
    }
    if let Ok(mut map) = pending_fetches.lock() {
        for (_, pf) in map.drain() {
            let _ = pf
                .request
                .resolver
                .send(diting::diting_net::InterceptResolution::Fail {
                    reason: "Aborted".to_string(),
                });
        }
    }
}

/// Tear down a removed context slot outside `BidiHub` lock.
pub(crate) async fn teardown_context_slot(mut slot: BidiContextSlot, close_engine: bool) {
    unblock_context_pauses(&slot.pending_fetches, &slot.pending_dialog);
    slot.nav_barrier.notify_waiters();
    if let Some(h) = slot.push_task.take() {
        h.abort();
    }
    if let Some(h) = slot.dialog_task.take() {
        h.abort();
    }
    if let Some(h) = slot.fetch_task.take() {
        h.abort();
    }
    if close_engine {
        close_session_and_wait(&slot.engine_session).await;
    }
}

/// Install BiDi bootstrap script, dialog listener, optional fetch listener, and
/// push listener on a freshly attached engine session. Must be called without
/// holding `BidiHub`.
#[allow(clippy::too_many_arguments)]
async fn arm_context_hooks(
    hub: &BidiHub,
    sid: &str,
    context_id: &str,
    engine_session: &str,
    nav_tx: &Arc<watch::Sender<bool>>,
    pending_dialog: &Arc<StdMutex<Option<BidiPendingDialog>>>,
    pending_fetches: &Arc<StdMutex<HashMap<String, BidiPendingFetch>>>,
    arm_fetch: bool,
) -> (
    Option<tokio::task::JoinHandle<()>>,
    Option<tokio::task::JoinHandle<()>>,
    Option<tokio::task::JoinHandle<()>>,
) {
    let _ = send_command(engine_session, |reply| SessionCommand::Page {
        op: PageOp::AddInitScript {
            identifier: "__diting_bidi_bootstrap".to_string(),
            source: bidi_bootstrap_script(),
            run_immediately: true,
        },
        reply,
    })
    .await;
    let _ = send_command(engine_session, |reply| SessionCommand::Page {
        op: PageOp::AddInitScript {
            identifier: "__diting_bidi_doc_open".to_string(),
            source: BIDI_DOC_OPEN_HOOK_JS.to_string(),
            run_immediately: true,
        },
        reply,
    })
    .await;

    let dialog_task = super::push::arm_dialog_on_context(
        hub.clone(),
        sid.to_string(),
        context_id.to_string(),
        engine_session,
        Arc::clone(pending_dialog),
    )
    .await;

    let fetch_task = if arm_fetch {
        super::push::arm_fetch_on_context(
            hub.clone(),
            sid.to_string(),
            context_id.to_string(),
            engine_session,
            Arc::clone(pending_fetches),
        )
        .await
    } else {
        None
    };

    let push_task = super::push::spawn_context_push(
        hub.clone(),
        sid.to_string(),
        context_id.to_string(),
        engine_session,
        nav_tx.subscribe(),
    )
    .await;

    (push_task, dialog_task, fetch_task)
}

/// Hidden console prefix emitted by the privileged `__diting_bidi_doc_open`
/// hook when `document.open()` + `document.close()` finishes reopening a
/// top-level or child-iframe document.
pub(crate) const BIDI_DOC_OPEN_PREFIX: &str = "\u{0}__diting_bidi_docopen__:";

const BIDI_DOC_OPEN_HOOK_JS: &str = r#"(function(){
var c=globalThis.__diting_cdp,wd=c&&c.wdReg;
if(!wd)return;
var PFX='\x00__diting_bidi_docopen__:';
var emit=typeof wd.__bidiEmit==='function'?wd.__bidiEmit:(globalThis.console&&typeof globalThis.console.log==='function'?globalThis.console.log.bind(globalThis.console):null);
var _setTO=globalThis.setTimeout,_toJson=JSON.stringify,_WSet=WeakSet,_WMap=WeakMap;
var hookedProtos=new _WSet(),docFrameMap=new _WMap(),winFrameMap=new _WMap(),docOpened=new _WSet();
function emitDocOpen(doc){
  if(!emit)return;
  var fid='';
  try{fid=docFrameMap.get(doc)||'';}catch(_){}
  if(!fid){try{var w=doc&&doc.defaultView;if(w)fid=winFrameMap.get(w)||'';}catch(_){}}
  var u='';
  try{u=String((doc&&doc.URL)||'');}catch(_){}
  var msg=PFX+_toJson({c:fid,u:u});
  try{
    if(typeof _setTO==='function'){_setTO(function(){try{emit(msg);}catch(_){}},10);}
    else{emit(msg);}
  }catch(_){try{emit(msg);}catch(_2){}}
}
function hookProto(proto){
  if(!proto||typeof proto!=='object'||hookedProtos.has(proto))return;
  hookedProtos.add(proto);
  var origOpen=proto.open,origClose=proto.close;
  if(typeof origOpen==='function'){
    proto.open=function open(){try{docOpened.add(this);}catch(_){}return origOpen.apply(this,arguments);};
  }
  if(typeof origClose==='function'){
    proto.close=function close(){
      var wasOpen=false;
      try{wasOpen=docOpened.has(this);if(wasOpen)docOpened.delete(this);}catch(_){}
      var r=origClose.apply(this,arguments);
      if(wasOpen)emitDocOpen(this);
      return r;
    };
  }
}
function hookDoc(doc,fid){
  if(!doc||typeof doc!=='object')return;
  if(typeof fid==='string'&&fid){
    try{docFrameMap.set(doc,fid);}catch(_){}
    try{var w0=doc.defaultView;if(w0)winFrameMap.set(w0,fid);}catch(_){}
  }
  try{var p=Object.getPrototypeOf(doc);if(p)hookProto(p);}catch(_){}
  try{var w1=doc.defaultView;if(w1&&w1.Document&&w1.Document.prototype)hookProto(w1.Document.prototype);}catch(_){}
  try{
    if(Object.prototype.hasOwnProperty.call(doc,'open')&&!doc.__diting_docopen_wrapped){
      var oo=doc.open,oc=doc.close;
      Object.defineProperty(doc,'__diting_docopen_wrapped',{value:true,configurable:true});
      if(typeof oo==='function'){
        doc.open=function open(){try{docOpened.add(this);}catch(_){}return oo.apply(this,arguments);};
      }
      if(typeof oc==='function'){
        doc.close=function close(){
          var wasOpen=false;
          try{wasOpen=docOpened.has(this);if(wasOpen)docOpened.delete(this);}catch(_){}
          var r=oc.apply(this,arguments);
          if(wasOpen)emitDocOpen(this);
          return r;
        };
      }
    }
  }catch(_){}
}
wd.__bidiHookDocOpen=hookDoc;
try{if(globalThis.Document&&globalThis.Document.prototype)hookProto(globalThis.Document.prototype);}catch(_){}
try{if(globalThis.HTMLDocument&&globalThis.HTMLDocument.prototype)hookProto(globalThis.HTMLDocument.prototype);}catch(_){}
try{if(globalThis.document)hookDoc(globalThis.document,'');}catch(_){}
})();"#;

/// Handle a `BIDI_DOC_OPEN_PREFIX` console envelope emitted after
/// `document.open(); ...; document.close();` on a top-level or child context.
pub(crate) fn handle_doc_open_event_locked(
    session: &mut BidiSession,
    top_cid: &str,
    uc: &str,
    rest: &str,
    ts: u64,
) {
    let payload: Value = serde_json::from_str(rest).unwrap_or(Value::Null);
    let fid = payload
        .get("c")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let doc_url = payload.get("u").and_then(Value::as_str).unwrap_or("");
    if let Some(child_id) = fid {
        let Some(cf) = session.extras.child_frames.get(child_id) else {
            return;
        };
        if cf.top_context_id != top_cid {
            return;
        }
        let url = if !doc_url.is_empty() {
            doc_url.to_string()
        } else {
            cf.url.clone()
        };
        let nav_id = session
            .extras
            .child_frame_last_nav
            .entry(child_id.to_string())
            .or_insert_with(|| uuid::Uuid::new_v4().to_string())
            .clone();
        let ev = json!({
            "context": child_id,
            "navigation": nav_id,
            "timestamp": ts,
            "url": url,
            "userContext": uc,
        });
        emit_event_locked(
            session,
            Some(child_id),
            Some(uc),
            "browsingContext.domContentLoaded",
            ev.clone(),
        );
        emit_event_locked(
            session,
            Some(child_id),
            Some(uc),
            "browsingContext.load",
            ev,
        );
        return;
    }
    let Some(slot) = session.contexts.get_mut(top_cid) else {
        return;
    };
    let url = if !doc_url.is_empty() {
        doc_url.to_string()
    } else {
        slot.url.clone()
    };
    if slot.meta.pending_deferred_load {
        slot.meta.pending_deferred_load = false;
        slot.meta.pending_parser_media = false;
        slot.meta.pending_inflight_iframes = false;
        let nav_id = slot
            .meta
            .pending_deferred_nav_id
            .take()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if slot.meta.last_nav_id.is_empty() {
                    slot.meta.last_nav_id = uuid::Uuid::new_v4().to_string();
                }
                slot.meta.last_nav_id.clone()
            });
        let barrier = Arc::clone(&slot.nav_barrier);
        emit_event_locked(
            session,
            Some(top_cid),
            Some(uc),
            "browsingContext.load",
            json!({
                "context": top_cid,
                "navigation": nav_id,
                "timestamp": ts,
                "url": url,
                "userContext": uc,
            }),
        );
        barrier.notify_waiters();
    } else {
        if slot.meta.last_nav_id.is_empty() {
            slot.meta.last_nav_id = uuid::Uuid::new_v4().to_string();
        }
        let nav_id = slot.meta.last_nav_id.clone();
        let ev = json!({
            "context": top_cid,
            "navigation": nav_id,
            "timestamp": ts,
            "url": url,
            "userContext": uc,
        });
        emit_event_locked(
            session,
            Some(top_cid),
            Some(uc),
            "browsingContext.domContentLoaded",
            ev.clone(),
        );
        emit_event_locked(session, Some(top_cid), Some(uc), "browsingContext.load", ev);
    }
}

/// Install a lightweight document-start init script suppressing the unprivileged
/// JS `setTimeout` `cancel` dispatch in `dom_hooks_js.rs` (where `markTrusted`
/// is gated by `cb_cdp_priv_gate`). Trusted auto-cancel for non-`"ignore"`
/// `unhandledPromptBehavior.file` policies is dispatched via privileged eval in
/// [`spawn_trusted_file_cancel`] upon receiving the `fileDialog` hook event.
pub(crate) async fn install_file_prompt_cfg(engine_session: &str, _file_ignore: bool) {
    let _ = send_command(engine_session, |reply| SessionCommand::Page {
        op: PageOp::AddInitScript {
            identifier: "__diting_bidi_file_cfg".to_string(),
            source: "globalThis.__diting_bidi_file_ignore=true;".to_string(),
            run_immediately: true,
        },
        reply,
    })
    .await;
}

/// If a `BIDI_EV_PREFIX` JSON payload is a `fileDialog` event for an element
/// whose user context auto-dismisses/accepts file prompts (`handler != "ignore"`),
/// return the element's `sharedId` so [`spawn_trusted_file_cancel`] can fire a
/// trusted `cancel` event via `EvalPrivileged`.
pub(crate) fn file_dialog_cancel_target(
    session: &BidiSession,
    uc: &str,
    rest: &str,
) -> Option<String> {
    if !rest.contains("\"fileDialog\"") {
        return None;
    }
    let payload: serde_json::Value = serde_json::from_str(rest).ok()?;
    if payload.get("e").and_then(serde_json::Value::as_str) != Some("fileDialog") {
        return None;
    }
    let el_sid = payload
        .get("s")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())?;
    let upb = session
        .extras
        .uc_unhandled_prompt
        .get(uc)
        .unwrap_or(&session.unhandled_prompt_behavior);
    if super::push::resolve_prompt_handler(upb, "file") == "ignore" {
        return None;
    }
    Some(el_sid.to_string())
}

/// Dispatch a trusted (`event.isTrusted === true`) `cancel` event on the
/// registered `<input type=file>` element outside the `BidiHub` lock.
pub(crate) fn spawn_trusted_file_cancel(engine_session: String, shared_id: String) {
    let sid_lit = serde_json::to_string(&shared_id).unwrap_or_else(|_| "\"\"".to_string());
    let script = format!(
        "(function(){{\
            var c=globalThis.__diting_cdp,m=c&&c.wdReg&&c.wdReg.map;\
            var el=m?m[{sid_lit}]:null;if(!el)return false;\
            var w=(el.ownerDocument&&el.ownerDocument.defaultView)||globalThis;\
            var EC=(w&&w.Event)||Event;\
            var ce=new EC('cancel',{{bubbles:true}});\
            if(c&&typeof c.markTrusted==='function')c.markTrusted(ce);\
            el.dispatchEvent(ce);return true;\
        }})()"
    );
    tokio::spawn(async move {
        let _ = send_command(&engine_session, |reply| SessionCommand::EvalPrivileged {
            script,
            timeout_ms: Some(1500),
            reply,
        })
        .await;
    });
}

/// Arm bootstrap, dialog, optional fetch, and push listeners on an engine tab
/// and assemble its [`BidiContextSlot`]. Must be called outside `BidiHub` lock.
pub(crate) async fn build_armed_context_slot(
    hub: &BidiHub,
    sid: &str,
    context_id: String,
    engine_session: String,
    user_context: &str,
    arm_fetch: bool,
) -> BidiContextSlot {
    let (file_ignore_opt, cache_bypass) = {
        let guard = hub.lock().await;
        match guard.sessions.get(sid) {
            Some(session) => {
                let upb = session
                    .extras
                    .uc_unhandled_prompt
                    .get(user_context)
                    .unwrap_or(&session.unhandled_prompt_behavior);
                (
                    Some(super::push::resolve_prompt_handler(upb, "file") == "ignore"),
                    session.cache_behavior_global == "bypass",
                )
            }
            None => (None, false),
        }
    };
    if let Some(fi) = file_ignore_opt {
        install_file_prompt_cfg(&engine_session, fi).await;
    }
    if cache_bypass {
        let _ = send_command(&engine_session, |reply| SessionCommand::Page {
            op: PageOp::CacheDisabled { disabled: true },
            reply,
        })
        .await;
    }
    let _ = send_command(&engine_session, |reply| SessionCommand::Page {
        op: PageOp::FetchParserMedia { enabled: true },
        reply,
    })
    .await;
    let realm_id = new_realm_id();
    let (nav_tx, _) = watch::channel(false);
    let nav_tx = Arc::new(nav_tx);
    let nav_barrier = Arc::new(Notify::new());
    let pending_dialog = Arc::new(StdMutex::new(None));
    let pending_fetches = Arc::new(StdMutex::new(HashMap::new()));

    let (push_task, dialog_task, fetch_task) = arm_context_hooks(
        hub,
        sid,
        &context_id,
        &engine_session,
        &nav_tx,
        &pending_dialog,
        &pending_fetches,
        arm_fetch,
    )
    .await;

    BidiContextSlot {
        meta: super::hub::BidiContextMeta {
            client_window: context_id.clone(),
            active: true,
            cache_bypass,
            last_nav_id: uuid::Uuid::new_v4().to_string(),
            ..Default::default()
        },
        context_id,
        engine_session,
        user_context: user_context.to_string(),
        url: "about:blank".to_string(),
        title: String::new(),
        realm_id,
        sandbox_realms: HashMap::new(),
        nav_commit_in_flight: nav_tx,
        nav_barrier,
        pending_fetches,
        pending_dialog,
        fetch_armed: fetch_task.is_some(),
        pressed_keys: Vec::new(),
        pressed_buttons: Vec::new(),
        push_task,
        dialog_task,
        fetch_task,
    }
}

/// Create a new top-level browsing context inside `sid` under `user_context`.
/// Installs BiDi bootstrap, dialog/fetch/push hooks, and matching session-level
/// `bidi_init_scripts`, then emits `browsingContext.contextCreated` and
/// `script.realmCreated`.
pub(crate) async fn create_bidi_context(
    hub: &BidiHub,
    sid: &str,
    user_context: &str,
    _background: bool,
) -> Result<(String, String), BidiError> {
    struct CreatePrep {
        _quota: BidiQuotaGuard,
        cookie_jar: Arc<diting::diting_net::CookieJar>,
        http_cache: Arc<diting::diting_net::HttpCache>,
        origin_ctx: diting::SharedOriginContext,
        storage_partition: String,
        proxy: Option<String>,
        proxy_bypass: Option<String>,
        accept_insecure_certs: bool,
        cache_bypass: bool,
        has_intercepts: bool,
        init_scripts: Vec<(String, String, bool)>,
    }

    let prep = {
        let guard = hub.lock().await;
        let session = guard
            .sessions
            .get(sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        let reg_key = session.user_contexts.get(user_context).ok_or_else(|| {
            BidiError::no_such_user_context(format!("unknown user context: {user_context}"))
        })?;
        let iso = guard.contexts_reg.get(reg_key).ok_or_else(|| {
            BidiError::no_such_user_context(format!(
                "missing context registry entry: {user_context}"
            ))
        })?;
        let quota = BidiQuotaGuard::reserve_context(&guard, session)?;
        let init_scripts: Vec<(String, String, bool)> = session
            .bidi_init_scripts
            .values()
            .filter(|sc| {
                sc.contexts.is_none()
                    && sc
                        .user_contexts
                        .as_ref()
                        .is_none_or(|ucs| ucs.iter().any(|u| u == user_context))
            })
            .map(|sc| (sc.id.clone(), sc.compiled_source.clone(), sc.needs_priv))
            .collect();
        CreatePrep {
            _quota: quota,
            cookie_jar: iso.cookie_jar.clone(),
            http_cache: iso.http_cache.clone(),
            origin_ctx: iso.origin_ctx.clone(),
            storage_partition: iso.storage_partition.clone(),
            proxy: iso.proxy.clone(),
            proxy_bypass: iso.proxy_bypass_list.clone(),
            accept_insecure_certs: session.accept_insecure_certs,
            cache_bypass: session.cache_behavior_global == "bypass",
            has_intercepts: !session.intercepts.is_empty(),
            init_scripts,
        }
    };

    let engine = {
        let mut mgr = SESSIONS.lock().await;
        mgr.evict_expired();
        mgr.create_with_context(
            Some("about:blank"),
            Some(prep.cookie_jar),
            Some(prep.http_cache),
            Some(prep.origin_ctx),
            Some(prep.storage_partition),
            prep.proxy,
            prep.proxy_bypass,
        )
    };
    let mut engine_guard = BidiEngineCancelGuard::new(engine.clone());

    if let Err(err) =
        send_command(&engine, |reply| SessionCommand::InitialNavigation { reply }).await
    {
        return Err(BidiError::from_session_err(err));
    }
    if prep.accept_insecure_certs {
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: PageOp::IgnoreCertErrors { ignore: true },
            reply,
        })
        .await;
    }
    if prep.cache_bypass {
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: PageOp::CacheDisabled { disabled: true },
            reply,
        })
        .await;
    }
    let _ = send_command(&engine, |reply| SessionCommand::Emulate {
        op: crate::session::EmulateOp::DeviceMetrics {
            width: 1280.0,
            height: 720.0,
            mobile: false,
            ratio: 1.0,
            panel: None,
            orientation: None,
        },
        reply,
    })
    .await;

    let context_id = new_context_id();
    let mut installed_scripts = Vec::new();
    for (script_id, src, needs_priv) in prep.init_scripts {
        let pfx = if needs_priv {
            "__diting_bidi_preload"
        } else {
            "bidi"
        };
        let eng_script_id = format!("{pfx}:{script_id}:{context_id}");
        if install_bidi_init_script_on_context(&engine, eng_script_id.clone(), src)
            .await
            .is_ok()
        {
            installed_scripts.push((script_id, eng_script_id));
        }
    }

    let engine_id = engine.clone();
    let slot = build_armed_context_slot(
        hub,
        sid,
        context_id.clone(),
        engine,
        user_context,
        prep.has_intercepts,
    )
    .await;

    let commit_err = {
        let mut guard = hub.lock().await;
        if guard.total_contexts() >= MAX_BIDI_TOTAL_CONTEXTS {
            Some((
                slot,
                BidiError::unknown_error("maximum WebDriver BiDi browsing contexts reached"),
            ))
        } else if let Some(session) = guard.sessions.get_mut(sid) {
            if session.contexts.len() >= MAX_BIDI_CONTEXTS_PER_SESSION {
                Some((
                    slot,
                    BidiError::unknown_error(format!(
                        "maximum WebDriver BiDi browsing contexts per session reached ({MAX_BIDI_CONTEXTS_PER_SESSION})"
                    )),
                ))
            } else {
                let _ = engine_guard.disarm();
                let info = context_info_json(&slot);
                let r_info = realm_info_json(&slot, None);
                let uc = slot.user_context.clone();
                session.contexts.insert(context_id.clone(), slot);
                session.context_order.push(context_id.clone());
                for (sc_id, eng_sc_id) in installed_scripts {
                    if let Some(sc) = session.bidi_init_scripts.get_mut(&sc_id) {
                        sc.engine_script_ids.insert(context_id.clone(), eng_sc_id);
                    }
                }
                emit_event_locked(
                    session,
                    Some(&context_id),
                    Some(&uc),
                    "browsingContext.contextCreated",
                    info,
                );
                emit_event_locked(
                    session,
                    Some(&context_id),
                    Some(&uc),
                    "script.realmCreated",
                    r_info,
                );
                None
            }
        } else {
            Some((slot, BidiError::invalid_session_id("session not found")))
        }
    };

    if let Some((slot, err)) = commit_err {
        let _ = engine_guard.disarm();
        teardown_context_slot(slot, true).await;
        return Err(err);
    }
    super::classic_bridge::sync_bidi_window_added(hub, sid, &context_id, &engine_id).await;
    Ok((context_id, "about:blank".to_string()))
}

fn build_destroyed_children(
    parent_id: &str,
    cw: &str,
    uc: &str,
    kids: &[BidiChildFrame],
    depth: usize,
) -> Value {
    if depth > 32 {
        return Value::Array(Vec::new());
    }
    let mut out = Vec::new();
    for cf in kids {
        if cf.parent_context_id == parent_id {
            let sub = build_destroyed_children(&cf.frame_id, cw, uc, kids, depth + 1);
            out.push(json!({
                "context": cf.frame_id,
                "url": cf.url,
                "userContext": uc,
                "children": sub,
                "originalOpener": Value::Null,
                "clientWindow": cw,
            }));
        }
    }
    Value::Array(out)
}

pub(crate) fn emit_destroyed_context_and_realms_locked(
    session: &mut BidiSession,
    slot: &BidiContextSlot,
) {
    let cid = slot.context_id.as_str();
    let uc = slot.user_context.clone();
    let cw = if slot.meta.client_window.is_empty() {
        cid
    } else {
        slot.meta.client_window.as_str()
    };
    let mut kids: Vec<BidiChildFrame> = session
        .extras
        .child_frames
        .values()
        .filter(|cf| cf.top_context_id == cid)
        .cloned()
        .collect();
    kids.sort_by(|a, b| a.frame_id.cmp(&b.frame_id));
    let kid_ids: std::collections::HashSet<&str> =
        kids.iter().map(|k| k.frame_id.as_str()).collect();
    session
        .extras
        .log_buffer
        .retain(|(c, _, _)| c != cid && !kid_ids.contains(c.as_str()));
    session.extras.extra_headers_by_ctx.remove(cid);
    for cf in &kids {
        session.extras.child_frame_last_nav.remove(&cf.frame_id);
    }
    let children_val = build_destroyed_children(cid, cw, &uc, &kids, 0);
    let info = context_info_with_children(slot, children_val);
    session
        .extras
        .child_frames
        .retain(|_, cf| cf.top_context_id != cid);
    let ts_now = now_millis();
    for cf in &kids {
        if let Some((ref nav_id, ref nav_url, _)) = cf.pending_nav {
            emit_event_locked(
                session,
                Some(&cf.frame_id),
                Some(&uc),
                "browsingContext.navigationFailed",
                json!({
                    "context": cf.frame_id,
                    "navigation": nav_id,
                    "timestamp": ts_now,
                    "url": nav_url,
                    "userContext": uc,
                }),
            );
        }
    }
    slot.meta.download_done.notify_waiters();
    for cf in &kids {
        for sb_r in cf.sandbox_realms.values() {
            emit_event_locked(
                session,
                Some(&cf.frame_id),
                Some(&uc),
                "script.realmDestroyed",
                json!({ "realm": sb_r }),
            );
        }
        emit_event_locked(
            session,
            Some(&cf.frame_id),
            Some(&uc),
            "script.realmDestroyed",
            json!({ "realm": cf.realm_id }),
        );
    }
    for sb_r in slot.sandbox_realms.values() {
        emit_event_locked(
            session,
            Some(cid),
            Some(&uc),
            "script.realmDestroyed",
            json!({ "realm": sb_r }),
        );
    }
    emit_event_locked(
        session,
        Some(cid),
        Some(&uc),
        "script.realmDestroyed",
        json!({ "realm": slot.realm_id }),
    );
    for sc in session.extras.screencasts.values_mut() {
        if sc.context_id == cid {
            sc.abort_task();
        }
    }
    session
        .extras
        .screencasts
        .retain(|_, sc| sc.context_id != cid);
    emit_event_locked(
        session,
        Some(cid),
        Some(&uc),
        "browsingContext.contextDestroyed",
        info,
    );
}

/// Close one browsing context inside `sid`, emitting `script.realmDestroyed`
/// and `browsingContext.contextDestroyed`.
pub(crate) async fn close_bidi_context(
    hub: &BidiHub,
    sid: &str,
    context_id: &str,
) -> Result<(), BidiError> {
    let (slot, cleared_ids) = {
        let mut guard = hub.lock().await;
        let session = guard
            .sessions
            .get_mut(sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        let slot = session.contexts.remove(context_id).ok_or_else(|| {
            BidiError::no_such_frame(format!("unknown browsing context: {context_id}"))
        })?;
        session.context_order.retain(|c| c != context_id);
        for sc in session.bidi_init_scripts.values_mut() {
            sc.engine_script_ids.remove(context_id);
        }
        let mut ids: Vec<String> = session
            .extras
            .child_frames
            .values()
            .filter(|cf| cf.top_context_id == context_id)
            .map(|cf| cf.frame_id.clone())
            .collect();
        ids.push(context_id.to_string());
        emit_destroyed_context_and_realms_locked(session, &slot);
        (slot, ids)
    };
    super::classic_bridge::sync_bidi_window_removed(hub, sid, context_id).await;
    super::input::clear_input_state_for_contexts(sid, &cleared_ids);
    teardown_context_slot(slot, true).await;
    Ok(())
}

/// Tear down an entire BiDi session: close all engine tabs, clear all registered
/// storage partitions, and drop all client outboxes.
pub(crate) async fn close_bidi_session(hub: &BidiHub, sid: &str) -> bool {
    let (slots, closed_context_ids, disposed_ctxs, existed) = {
        let mut guard = hub.lock().await;
        let Some(mut session) = guard.sessions.remove(sid) else {
            return false;
        };
        let mut closed_context_ids: Vec<String> = session
            .contexts
            .keys()
            .chain(session.extras.child_frames.keys())
            .cloned()
            .collect();
        let mut slots = Vec::with_capacity(session.contexts.len());
        let order = std::mem::take(&mut session.context_order);
        for cid in order {
            if let Some(slot) = session.contexts.remove(&cid) {
                emit_destroyed_context_and_realms_locked(&mut session, &slot);
                slots.push(slot);
            }
        }
        let stray: Vec<BidiContextSlot> = session.contexts.drain().map(|(_, s)| s).collect();
        for slot in stray {
            if !closed_context_ids.iter().any(|c| c == &slot.context_id) {
                closed_context_ids.push(slot.context_id.clone());
            }
            emit_destroyed_context_and_realms_locked(&mut session, &slot);
            slots.push(slot);
        }
        for sc in session.extras.screencasts.values_mut() {
            sc.abort_task();
        }
        session.extras.screencasts.clear();
        super::network::cleanup_session_network_state(&mut session, &closed_context_ids);
        let mut disposed_ctxs = Vec::new();
        for (_, reg_key) in session.user_contexts.drain() {
            if let Some(iso) = guard.contexts_reg.remove_non_default(&reg_key) {
                disposed_ctxs.push(iso);
            }
        }
        session.clients.clear();
        (slots, closed_context_ids, disposed_ctxs, true)
    };
    if !closed_context_ids.is_empty() {
        super::input::clear_input_state_for_contexts(sid, &closed_context_ids);
    }
    for slot in slots {
        teardown_context_slot(slot, true).await;
    }
    for iso in disposed_ctxs {
        iso.clear_storage();
    }
    existed
}

/// Emit console calls drained directly from an `EvalRemote`/`CallOn` command
/// reply as BiDi `script.message` (when carrying `BIDI_CHANNEL_PREFIX`) or
/// `log.entryAdded` (ignoring internal NUL-prefixed engine/CDP sentinels).
pub(crate) async fn emit_console_calls(
    hub: &BidiHub,
    sid: &str,
    context_id: &str,
    calls: Vec<(String, String, String)>,
) {
    if calls.is_empty() {
        return;
    }
    let calls = super::log::normalize_loc_fragment_calls(calls);
    let ts = now_millis();
    let mut async_actions = Vec::new();
    let mut file_cancels: Vec<(String, String)> = Vec::new();
    {
        let mut guard = hub.lock().await;
        let Some(session) = guard.sessions.get_mut(sid) else {
            return;
        };
        let Some(slot) = session.contexts.get(context_id) else {
            return;
        };
        let realm_id = slot.realm_id.clone();
        let uc = slot.user_context.clone();
        let eng = slot.engine_session.clone();
        for (level, text, url) in calls {
            if let Some(rest) = text.strip_prefix(BIDI_CHANNEL_PREFIX) {
                super::hub::emit_channel_message_locked(session, context_id, None, rest);
                continue;
            }
            if let Some(rest) = text.strip_prefix(BIDI_EV_PREFIX) {
                if let Some(el_sid) = file_dialog_cancel_target(session, &uc, rest) {
                    file_cancels.push((eng.clone(), el_sid));
                }
                if let Some(act) =
                    super::log::handle_bidi_internal_ev_locked(session, context_id, &uc, rest, ts)
                {
                    async_actions.push(act);
                }
                continue;
            }
            if let Some(rest) = text.strip_prefix(BIDI_DOC_OPEN_PREFIX) {
                handle_doc_open_event_locked(session, context_id, &uc, rest, ts);
                continue;
            }
            if let Some(rest) =
                text.strip_prefix(super::browsing_context_frames::ENGINE_FRAME_EVENT_PREFIX)
            {
                super::browsing_context_frames::handle_engine_frame_event_locked(
                    session, context_id, &uc, rest, ts,
                );
                continue;
            }
            if text.starts_with('\0') {
                continue;
            }
            if let Some((target_ctx, _target_realm, entry)) =
                super::log::resolve_and_build_log_entry_locked(
                    session, &level, &text, &url, context_id, &realm_id, &uc, ts,
                )
            {
                emit_and_buffer_log_locked(session, &target_ctx, &uc, entry);
            }
        }
    }
    for (eng, el_sid) in file_cancels {
        spawn_trusted_file_cancel(eng, el_sid);
    }
    if !async_actions.is_empty() {
        super::popup::run_async_actions(hub, sid, async_actions).await;
    }
}
