//! W3C WebDriver BiDi `input` domain:
//! `input.performActions`, `input.releaseActions`, `input.setFiles`.
//!
//! Lock discipline: `BidiHub` and `INPUT_STATES` are NEVER held across `.await`.

#[path = "input_validate.rs"]
mod input_validate;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use diting::diting_js::{
    NativeInputOp, NativeKeyEvent, NativeKeyKind, NativeMouseEvent, NativeMouseKind,
};
use serde_json::{Value, json};

use crate::session::{SessionCommand, SessionError, send_command};

use super::envelope::BidiError;
use super::hub::{BidiContextRef, BidiHub, emit_console_calls, resolve_context};
use super::remote_value::BIDI_SERIALIZE_HELPER_JS;

use input_validate::{
    ActionSource, ActionStep, ContextInputState, CtxGeom, JS_FRAME_AND_HIT_HELPERS,
    JS_IS_DISABLED_HELPER, MAX_FILE_INPUT_COUNT, MappedKey, Origin, PointerProps, PointerType,
    SourceKind, TouchBatchItem, build_touch_batch_js, buttons_mask, check_viewport_bounds,
    js_opt_str, js_str, load_ctx_state, map_webdriver_key, modifiers_mask, parse_action_sources,
    pointer_props_json, read_file_specs, remove_ctx_state, save_ctx_state, take_ctx_state,
};

const MAX_TICK_SLEEP_MS: u64 = 30_000;
const INPUT_TIMEOUT_MS: u64 = 15_000;
const DBLCLICK_INTERVAL_MS: u64 = 550;

/// Clear cached per-context pointer/wheel/key input state (e.g. on cross-document
/// navigation or context close so reused frame IDs start with fresh coordinates).
pub(crate) fn clear_input_state_for_contexts(sid: &str, ctx_ids: &[String]) {
    for cid in ctx_ids {
        remove_ctx_state(sid, cid);
    }
}

/// Dispatch any `input.*` command for active session `sid`.
pub(crate) async fn dispatch(
    hub: &BidiHub,
    sid: &str,
    method: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    match method {
        "input.performActions" => handle_perform_actions(hub, sid, params).await,
        "input.releaseActions" => handle_release_actions(hub, sid, params).await,
        "input.setFiles" => handle_set_files(hub, sid, params).await,
        _ => Err(BidiError::unknown_command(format!(
            "unknown input command: {method}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Engine transport & origin geometry
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct ExecCtx<'a> {
    hub: &'a BidiHub,
    sid: &'a str,
    ctx: &'a BidiContextRef,
}

fn map_session_err_for_input(err: SessionError) -> BidiError {
    match err {
        SessionError::NotFound(m) | SessionError::Expired(m) | SessionError::ThreadDied(m) => {
            BidiError::no_such_frame(m)
        }
        other => BidiError::from_session_err(other),
    }
}

async fn eval_priv_json(
    ec: &ExecCtx<'_>,
    script: String,
    timeout_ms: u64,
) -> Result<Value, BidiError> {
    let (out, _, calls, _) = send_command(&ec.ctx.engine_session, |reply| {
        SessionCommand::EvalRemotePrivileged {
            script,
            await_promise: false,
            return_by_value: true,
            timeout_ms: Some(timeout_ms),
            reply,
        }
    })
    .await
    .map_err(map_session_err_for_input)?;
    emit_console_calls(ec.hub, ec.sid, &ec.ctx.context_id, calls).await;
    if let Some(exc) = out.exception {
        return Err(BidiError::unknown_error(exc.text()));
    }
    Ok(out.info.value.unwrap_or(Value::Null))
}

async fn dispatch_op(ec: &ExecCtx<'_>, op: NativeInputOp) -> Result<(), BidiError> {
    let (_, calls, _) = send_command(&ec.ctx.engine_session, |reply| {
        SessionCommand::DispatchInput {
            op: Box::new(op),
            timeout_ms: Some(INPUT_TIMEOUT_MS),
            reply,
        }
    })
    .await
    .map_err(map_session_err_for_input)?;
    emit_console_calls(ec.hub, ec.sid, &ec.ctx.context_id, calls).await;
    Ok(())
}

async fn resolve_origin_point(
    ec: &ExecCtx<'_>,
    origin: &Origin,
    cur_xy: (f64, f64),
    xy: (f64, f64),
) -> Result<(CtxGeom, f64, f64), BidiError> {
    let fid_lit = js_opt_str(ec.ctx.frame_id.as_deref());
    let sid_lit = match origin {
        Origin::Element(s) => js_str(s),
        _ => "null".to_string(),
    };
    let script = format!(
        "(function(){{var __fid={fid_lit},__sid={sid_lit};{JS_FRAME_AND_HIT_HELPERS}\
         var __vw=__tWin.innerWidth||(__tDoc.documentElement&&__tDoc.documentElement.clientWidth)||1280;\
         var __vh=__tWin.innerHeight||(__tDoc.documentElement&&__tDoc.documentElement.clientHeight)||720;\
         if(__sid===null)return{{ox:__ox,oy:__oy,vw:__vw,vh:__vh}};\
         var __wd=__c&&__c.wdReg,__el=(__wd&&__wd.map&&__wd.map[__sid])||null;\
         if(!__el&&__tWin!==globalThis&&__tWin.__diting_cdp&&__tWin.__diting_cdp.wdReg&&__tWin.__diting_cdp.wdReg.map)\
           __el=__tWin.__diting_cdp.wdReg.map[__sid]||null;\
         if(!__el||__el.nodeType!==1||__el.isConnected===false||typeof __el.getBoundingClientRect!=='function')\
           return{{__err:'no_such_element'}};\
         var __rects=typeof __el.getClientRects==='function'?__el.getClientRects():null,__r=null;\
         if(__rects&&__rects.length>0){{\
           for(var __i=0;__i<__rects.length;__i++)if(__rects[__i].width!==0&&__rects[__i].height!==0){{__r=__rects[__i];break;}}\
           if(!__r)__r=__rects[0];\
         }}\
         if(!__r)__r=__el.getBoundingClientRect();\
         var __rl=Math.min(__r.left,__r.right),__rr=Math.max(__r.left,__r.right);\
         var __rt=Math.min(__r.top,__r.bottom),__rb=Math.max(__r.top,__r.bottom);\
         var __cl=Math.max(0,__rl),__cr=Math.min(__vw,__rr),__ct=Math.max(0,__rt),__cb=Math.min(__vh,__rb);\
         var __cx=(__cl<__cr)?(__cl+__cr)/2:(__rl+__rr)/2,__cy=(__ct<__cb)?(__ct+__cb)/2:(__rt+__rb)/2;\
         return{{ox:__ox,oy:__oy,vw:__vw,vh:__vh,cx:__cx,cy:__cy}};}})()"
    );
    let val = eval_priv_json(ec, script, 5_000).await?;
    if let Some(err) = val.get("__err").and_then(Value::as_str) {
        return match err {
            "no_such_frame" => Err(BidiError::no_such_frame(format!(
                "unknown browsing context: {}",
                ec.ctx.context_id
            ))),
            _ => Err(BidiError::new(
                "no such element",
                "unknown or non-element origin",
            )),
        };
    }
    let geom = CtxGeom {
        ox: val.get("ox").and_then(Value::as_f64).unwrap_or(0.0),
        oy: val.get("oy").and_then(Value::as_f64).unwrap_or(0.0),
        vw: val.get("vw").and_then(Value::as_f64).unwrap_or(1280.0),
        vh: val.get("vh").and_then(Value::as_f64).unwrap_or(720.0),
    };
    let (tx, ty) = match origin {
        Origin::Viewport => xy,
        Origin::Pointer => (cur_xy.0 + xy.0, cur_xy.1 + xy.1),
        Origin::Element(_) => (
            val.get("cx").and_then(Value::as_f64).unwrap_or(0.0) + xy.0,
            val.get("cy").and_then(Value::as_f64).unwrap_or(0.0) + xy.1,
        ),
    };
    Ok((geom, tx, ty))
}

async fn query_ctx_geom(ec: &ExecCtx<'_>) -> Result<CtxGeom, BidiError> {
    let (geom, _, _) = resolve_origin_point(ec, &Origin::Viewport, (0.0, 0.0), (0.0, 0.0)).await?;
    Ok(geom)
}

// ---------------------------------------------------------------------------
// Keyboard dispatch (location, repeat, Shift, Ctrl/Meta Cut/Copy/Paste)
// ---------------------------------------------------------------------------

async fn dispatch_key_js(
    ec: &ExecCtx<'_>,
    kind: NativeKeyKind,
    mapped: &MappedKey,
    modifiers: i64,
    repeat: bool,
) -> Result<bool, BidiError> {
    let fid_lit = js_opt_str(ec.ctx.frame_id.as_deref());
    let ev_type = if kind == NativeKeyKind::KeyUp {
        "keyup"
    } else {
        "keydown"
    };
    let (key_lit, code_lit) = (js_str(&mapped.key), js_str(&mapped.code));
    let (alt, ctrl, meta, shift) = (
        (modifiers & 1) != 0,
        (modifiers & 2) != 0,
        (modifiers & 4) != 0,
        (modifiers & 8) != 0,
    );
    let send_press =
        kind == NativeKeyKind::KeyDown && mapped.printable && (modifiers & 0b0111) == 0;
    let is_enter = kind == NativeKeyKind::KeyDown && mapped.key == "Enter";
    let script = format!(
        "(function(){{var __fid={fid_lit};{JS_FRAME_AND_HIT_HELPERS}\
         var el=__tDoc.activeElement,inClosed=false;\
         for(var i=0;el&&i<32;i++){{\
           if(el._shadowRoot&&!el.shadowRoot)inClosed=true;\
           var sr=el.shadowRoot||el._shadowRoot;if(sr&&sr.activeElement){{el=sr.activeElement;continue;}}\
           if(!__fid&&el.tagName==='IFRAME'){{\
             var fh=__c&&__c.iframeHandles?__c.iframeHandles(el,true):null,id=(fh&&fh.doc)||el.contentDocument;\
             if(id){{__tDoc=id;__tWin=(fh&&fh.win)||el.contentWindow||__tWin;el=id.activeElement;continue;}}\
           }}break;}}\
         var tgt=el||__tDoc.body||__tDoc.documentElement||__tDoc,KC=__tWin.KeyboardEvent||KeyboardEvent;\
         var base={{key:{key_lit},code:{code_lit},location:{loc},bubbles:true,cancelable:true,composed:true,view:__tWin,\
           altKey:{alt},ctrlKey:{ctrl},metaKey:{meta},shiftKey:{shift},repeat:{repeat},keyCode:{vk},charCode:0,which:{vk}}};\
         var notPrev=tgt.dispatchEvent(__mk(new KC('{ev_type}',base))),shouldInsert=false,insertedInJs=false;\
         if(notPrev&&{send_press}){{\
           var cc=({key_lit}).charCodeAt(0)||0;\
           shouldInsert=tgt.dispatchEvent(__mk(new KC('keypress',Object.assign({{}},base,{{keyCode:cc,charCode:cc,which:cc}}))));\
           if(shouldInsert&&inClosed&&(tgt.tagName==='INPUT'||tgt.tagName==='TEXTAREA')&&!tgt.disabled&&!tgt.readOnly){{\
             var ch={key_lit},v=String(tgt.value||'');\
             var s=typeof tgt.selectionStart==='number'?tgt.selectionStart:v.length;\
             var e=typeof tgt.selectionEnd==='number'?tgt.selectionEnd:s;\
             if(e<s){{var tmp=s;s=e;e=tmp;}}\
             var IC=__tWin.InputEvent||__tWin.Event||Event;\
             var biOk=tgt.dispatchEvent(__mk(new IC('beforeinput',{{bubbles:true,cancelable:true,composed:true,data:ch,inputType:'insertText'}})));\
             if(biOk){{\
               tgt.value=v.slice(0,s)+ch+v.slice(e);\
               try{{tgt.setSelectionRange(s+ch.length,s+ch.length);}}catch(_){{}}\
               tgt.dispatchEvent(__mk(new IC('input',{{bubbles:true,composed:true,data:ch,inputType:'insertText'}})));\
             }}\
             insertedInJs=true;\
           }}\
         }}else if(notPrev&&{is_enter}){{\
           tgt.dispatchEvent(__mk(new KC('keypress',Object.assign({{}},base,{{keyCode:13,charCode:13,which:13}}))));\
         }}\
         return{{notPrev:notPrev,shouldInsert:shouldInsert&&!insertedInJs}};}})()",
        loc = mapped.location,
        vk = mapped.vk,
    );
    let val = eval_priv_json(ec, script, INPUT_TIMEOUT_MS).await?;
    if val.get("__err").and_then(Value::as_str) == Some("no_such_frame") {
        return Err(BidiError::no_such_frame(format!(
            "unknown browsing context: {}",
            ec.ctx.context_id
        )));
    }
    if val
        .get("shouldInsert")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && !mapped.key.is_empty()
    {
        dispatch_op(
            ec,
            NativeInputOp::InsertText {
                text: mapped.key.clone(),
            },
        )
        .await?;
    }
    Ok(val.get("notPrev").and_then(Value::as_bool).unwrap_or(true))
}

async fn handle_clipboard_shortcut(
    ec: &ExecCtx<'_>,
    cmd: char,
    clipboard: &mut String,
) -> Result<(), BidiError> {
    let fid_lit = js_opt_str(ec.ctx.frame_id.as_deref());
    match cmd {
        'c' | 'x' => {
            let do_cut = cmd == 'x';
            let script = format!(
                "(function(){{var __fid={fid_lit};{JS_FRAME_AND_HIT_HELPERS}\
                 var el=__tDoc.activeElement;\
                 for(var i=0;el&&i<32;i++){{var sr=el.shadowRoot||el._shadowRoot;if(sr&&sr.activeElement){{el=sr.activeElement;continue;}}break;}}\
                 if(el&&(el.tagName==='INPUT'||el.tagName==='TEXTAREA')){{\
                   var v=String(el.value||''),s=typeof el.selectionStart==='number'?el.selectionStart:0,\
                       e=typeof el.selectionEnd==='number'?el.selectionEnd:s;\
                   if(e<s){{var tmp=s;s=e;e=tmp;}}\
                   var sel=v.slice(s,e);\
                   if({do_cut}&&e>s&&!el.disabled&&!el.readOnly){{\
                     el.value=v.slice(0,s)+v.slice(e);try{{el.setSelectionRange(s,s);}}catch(_){{}}\
                     var IC=__tWin.InputEvent||__tWin.Event||Event;\
                     el.dispatchEvent(__mk(new IC('input',{{bubbles:true,composed:true,inputType:'deleteByCut'}})));\
                   }}return{{text:sel}};}}\
                 var gs=__tWin.getSelection?__tWin.getSelection():null;\
                 return{{text:gs?String(gs.toString()||''):''}};}})()"
            );
            let val = eval_priv_json(ec, script, 5_000).await?;
            if let Some(t) = val.get("text").and_then(Value::as_str)
                && !t.is_empty()
            {
                *clipboard = t.to_string();
            }
        }
        'v' if !clipboard.is_empty() => {
            dispatch_op(
                ec,
                NativeInputOp::InsertText {
                    text: clipboard.clone(),
                },
            )
            .await?;
        }
        _ => {}
    }
    Ok(())
}

async fn dispatch_key_step(
    ec: &ExecCtx<'_>,
    kind: NativeKeyKind,
    raw: &str,
    modifiers: i64,
    repeat: bool,
    clipboard: &mut String,
) -> Result<(), BidiError> {
    let mapped = map_webdriver_key(raw, (modifiers & 8) != 0);
    let shortcut =
        if kind == NativeKeyKind::KeyDown && (modifiers & 0b0110) != 0 && (modifiers & 0b0001) == 0
        {
            match mapped.key.as_str() {
                "c" | "C" => Some('c'),
                "x" | "X" => Some('x'),
                "v" | "V" => Some('v'),
                _ => None,
            }
        } else {
            None
        };
    if let Some(cmd) = shortcut {
        if dispatch_key_js(ec, kind, &mapped, modifiers, repeat).await? {
            handle_clipboard_shortcut(ec, cmd, clipboard).await?;
        }
        return Ok(());
    }
    let in_closed_shadow = if mapped.location == 0 && !repeat && ec.ctx.frame_id.is_none() {
        let probe = "(function(){try{var e=document.activeElement;for(var i=0;e&&i<32;i++){if(e._shadowRoot&&!e.shadowRoot)return true;var s=e.shadowRoot||e._shadowRoot;if(s&&s.activeElement){e=s.activeElement;continue;}break;}}catch(_){}return false;})()";
        eval_priv_json(ec, probe.to_string(), 2_000)
            .await
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    } else {
        false
    };
    if mapped.location != 0 || repeat || ec.ctx.frame_id.is_some() || in_closed_shadow {
        let _ = dispatch_key_js(ec, kind, &mapped, modifiers, repeat).await?;
        return Ok(());
    }
    let text = if kind == NativeKeyKind::KeyDown && mapped.printable && (modifiers & 0b0111) == 0 {
        mapped.key.clone()
    } else {
        String::new()
    };
    dispatch_op(
        ec,
        NativeInputOp::Key(NativeKeyEvent {
            kind,
            key: mapped.key,
            code: mapped.code,
            text,
            modifiers,
            vk: mapped.vk,
            repeat: false,
            commands: Vec::new(),
        }),
    )
    .await
}

// ---------------------------------------------------------------------------
// Mouse, Pen, Touch, and Wheel dispatch
// ---------------------------------------------------------------------------

async fn dispatch_mouse(
    ec: &ExecCtx<'_>,
    kind: NativeMouseKind,
    xy: (f64, f64),
    btn_btns: (u32, u64),
    cc_mods: (u64, u64),
) -> Result<(), BidiError> {
    dispatch_op(
        ec,
        NativeInputOp::Mouse(NativeMouseEvent {
            kind,
            x: xy.0,
            y: xy.1,
            button_code: btn_btns.0.min(4) as u8,
            buttons: btn_btns.1,
            click_count: cc_mods.0,
            modifiers: cc_mods.1,
        }),
    )
    .await
}

async fn dispatch_contextmenu_js(
    ec: &ExecCtx<'_>,
    xy: (f64, f64),
    btn_btns: (u32, u64),
    modifiers: i64,
    suppress_click: bool,
) -> Result<(), BidiError> {
    let fid_lit = js_opt_str(ec.ctx.frame_id.as_deref());
    let (alt, ctrl, meta, shift) = (
        (modifiers & 1) != 0,
        (modifiers & 2) != 0,
        (modifiers & 4) != 0,
        (modifiers & 8) != 0,
    );
    let script = format!(
        "(function(){{var __fid={fid_lit};{JS_FRAME_AND_HIT_HELPERS}\
         if({suppress_click}){{try{{globalThis.__diting_mouse_down=null;}}catch(_){{}}}}\
         var tgt=__hitEl({x},{y}),MC=__tWin.MouseEvent||MouseEvent;\
         tgt.dispatchEvent(__mk(new MC('contextmenu',{{bubbles:true,cancelable:true,composed:true,view:__tWin,\
           clientX:{x},clientY:{y},button:{b},buttons:{bs},altKey:{alt},ctrlKey:{ctrl},metaKey:{meta},shiftKey:{shift}}})));\
         return true;}})()",
        x = xy.0,
        y = xy.1,
        b = btn_btns.0,
        bs = btn_btns.1,
    );
    let _ = eval_priv_json(ec, script, 5_000).await?;
    Ok(())
}

async fn select_block_for_tripleclick_js(
    ec: &ExecCtx<'_>,
    xy: (f64, f64),
) -> Result<(), BidiError> {
    let fid_lit = js_opt_str(ec.ctx.frame_id.as_deref());
    let script = format!(
        "(function(){{var __fid={fid_lit};{JS_FRAME_AND_HIT_HELPERS}\
         var sel=__tWin.getSelection?__tWin.getSelection():null;\
         if(!sel||String(sel.toString()||'').length>0)return false;\
         var tgt=__hitEl({x},{y});if(!tgt||tgt.nodeType!==1)return false;\
         var r=__tDoc.createRange();r.selectNodeContents(tgt);sel.removeAllRanges();sel.addRange(r);return true;}})()",
        x = xy.0,
        y = xy.1,
    );
    let _ = eval_priv_json(ec, script, 5_000).await?;
    Ok(())
}

async fn dispatch_pen_js(
    ec: &ExecCtx<'_>,
    events: &[(&str, Value)],
    xy: (f64, f64),
) -> Result<(), BidiError> {
    let fid_lit = js_opt_str(ec.ctx.frame_id.as_deref());
    let spec: Vec<Value> = events
        .iter()
        .map(|(ty, init)| json!({ "type": ty, "init": init }))
        .collect();
    let spec_lit = serde_json::to_string(&spec).unwrap_or_else(|_| "[]".into());
    let script = format!(
        "(function(){{var __fid={fid_lit};{JS_FRAME_AND_HIT_HELPERS}\
         var tgt=__hitEl({x},{y}),PC=__tWin.PointerEvent||PointerEvent,list={spec_lit};\
         for(var i=0;i<list.length;i++){{\
           var it=list[i],t=it.type,nb=(t==='pointerenter'||t==='pointerleave');\
           tgt.dispatchEvent(__mk(new PC(t,Object.assign({{bubbles:!nb,cancelable:!nb,composed:!nb,view:__tWin}},it.init))));\
         }}return true;}})()",
        x = xy.0,
        y = xy.1,
    );
    let val = eval_priv_json(ec, script, INPUT_TIMEOUT_MS).await?;
    if val.get("__err").and_then(Value::as_str) == Some("no_such_frame") {
        return Err(BidiError::no_such_frame(format!(
            "unknown browsing context: {}",
            ec.ctx.context_id
        )));
    }
    Ok(())
}

async fn dispatch_touch_batch_js(
    ec: &ExecCtx<'_>,
    phase: &str,
    items: &[TouchBatchItem],
    modifiers: i64,
) -> Result<(), BidiError> {
    let script = build_touch_batch_js(ec.ctx.frame_id.as_deref(), phase, items, modifiers);
    let val = eval_priv_json(ec, script, INPUT_TIMEOUT_MS).await?;
    if val.get("__err").and_then(Value::as_str) == Some("no_such_frame") {
        return Err(BidiError::no_such_frame(format!(
            "unknown browsing context: {}",
            ec.ctx.context_id
        )));
    }
    Ok(())
}

async fn dispatch_wheel_step(
    ec: &ExecCtx<'_>,
    geom: CtxGeom,
    xy: (f64, f64),
    delta: (i64, i64),
    modifiers: i64,
) -> Result<(), BidiError> {
    if modifiers == 0 && ec.ctx.frame_id.is_none() {
        return dispatch_op(
            ec,
            NativeInputOp::Wheel {
                x: geom.ox + xy.0,
                y: geom.oy + xy.1,
                dx: delta.0 as f64,
                dy: delta.1 as f64,
            },
        )
        .await;
    }
    let fid_lit = js_opt_str(ec.ctx.frame_id.as_deref());
    let (alt, ctrl, meta, shift) = (
        (modifiers & 1) != 0,
        (modifiers & 2) != 0,
        (modifiers & 4) != 0,
        (modifiers & 8) != 0,
    );
    let script = format!(
        "(function(){{var __fid={fid_lit};{JS_FRAME_AND_HIT_HELPERS}\
         var tgt=__hitEl({x},{y}),WC=__tWin.WheelEvent||WheelEvent,EC=__tWin.Event||Event;\
         var notPrev=tgt.dispatchEvent(__mk(new WC('wheel',{{bubbles:true,cancelable:true,composed:true,view:__tWin,\
           clientX:{x},clientY:{y},deltaX:{dx},deltaY:{dy},deltaZ:0,deltaMode:0,\
           altKey:{alt},ctrlKey:{ctrl},metaKey:{meta},shiftKey:{shift}}})));\
         if(notPrev&&({dx}!==0||{dy}!==0)){{\
           var se=__tDoc.scrollingElement||__tDoc.documentElement||__tDoc.body;\
           var cur=tgt,scrolled=null;\
           for(var i=0;cur&&cur.nodeType===1&&cur!==se&&i<64;i++,cur=cur.parentElement){{\
             var cs=__tWin.getComputedStyle?__tWin.getComputedStyle(cur):null;\
             var ox=cs?cs.overflowX:'',oy=cs?cs.overflowY:'';\
             var canX=({dx}!==0)&&(ox==='auto'||ox==='scroll')&&(cur.scrollWidth>cur.clientWidth);\
             var canY=({dy}!==0)&&(oy==='auto'||oy==='scroll')&&(cur.scrollHeight>cur.clientHeight);\
             if(canX||canY){{\
               var bx=cur.scrollLeft||0,by=cur.scrollTop||0;\
               var nx=Math.max(0,Math.min(cur.scrollWidth-cur.clientWidth,bx+{dx}));\
               var ny=Math.max(0,Math.min(cur.scrollHeight-cur.clientHeight,by+{dy}));\
               cur.scrollLeft=nx;cur.scrollTop=ny;\
               if(cur.scrollLeft!==bx||cur.scrollTop!==by){{scrolled=cur;break;}}\
             }}\
           }}\
           if(!scrolled&&se){{\
             var sbx=se.scrollLeft||0,sby=se.scrollTop||0;\
             var maxX=Math.max(0,(se.scrollWidth||0)-(__tWin.innerWidth||se.clientWidth||0));\
             var maxY=Math.max(0,(se.scrollHeight||0)-(__tWin.innerHeight||se.clientHeight||0));\
             se.scrollLeft=Math.max(0,Math.min(maxX,sbx+{dx}));\
             se.scrollTop=Math.max(0,Math.min(maxY,sby+{dy}));\
             if(se.scrollLeft!==sbx||se.scrollTop!==sby)scrolled=__tDoc;\
           }}\
           if(scrolled){{\
             var isDoc=(scrolled===__tDoc);\
             scrolled.dispatchEvent(__mk(new EC('scroll',{{bubbles:isDoc,cancelable:false}})));\
           }}\
         }}return true;}})()",
        x = xy.0,
        y = xy.1,
        dx = delta.0,
        dy = delta.1,
    );
    let _ = eval_priv_json(ec, script, INPUT_TIMEOUT_MS).await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// input.performActions & input.releaseActions
// ---------------------------------------------------------------------------

enum InterpAction {
    PointerMove {
        src_id: String,
        pt: PointerType,
        geom: CtxGeom,
        start: (f64, f64),
        target: (f64, f64),
        duration: u64,
        props: PointerProps,
    },
    WheelScroll {
        geom: CtxGeom,
        xy: (f64, f64),
        delta: (i64, i64),
        prev: (i64, i64),
        duration: u64,
    },
}

struct TickState<'a> {
    state: &'a mut ContextInputState,
    pressed_keys: &'a mut Vec<String>,
    pressed_buttons: &'a mut Vec<u32>,
}

async fn dispatch_pointer_move_at(
    ec: &ExecCtx<'_>,
    ts: &mut TickState<'_>,
    move_spec: (&str, PointerType, CtxGeom, (f64, f64), PointerProps),
) -> Result<(), BidiError> {
    let (src_id, pt, geom, (tx, ty), props) = move_spec;
    let ps = ts.state.ensure_pointer(src_id, pt);
    let moved = (tx - ps.x).abs() >= 1e-9 || (ty - ps.y).abs() >= 1e-9;
    (ps.x, ps.y) = (tx, ty);
    let (is_down, pid, ptr_btns) = (
        !ps.pressed_buttons.is_empty(),
        ps.pointer_id,
        buttons_mask(&ps.pressed_buttons),
    );
    let mods = modifiers_mask(ts.pressed_keys);
    match pt {
        PointerType::Mouse if moved => {
            dispatch_mouse(
                ec,
                NativeMouseKind::Move,
                (geom.ox + tx, geom.oy + ty),
                (0, buttons_mask(ts.pressed_buttons)),
                (0, mods as u64),
            )
            .await
        }
        PointerType::Pen if is_down => {
            let init = pointer_props_json("pen", pid, (tx, ty), (-1, ptr_btns), mods, props, 0.5);
            dispatch_pen_js(ec, &[("pointermove", init)], (tx, ty)).await
        }
        PointerType::Touch if is_down => {
            let init = pointer_props_json("touch", pid, (tx, ty), (-1, 1), mods, props, 0.5);
            let item = TouchBatchItem {
                pointer_id: pid,
                x: tx,
                y: ty,
                init,
            };
            dispatch_touch_batch_js(ec, "move", &[item], mods).await
        }
        _ => Ok(()),
    }
}

async fn exec_touch_tick_batch(
    ec: &ExecCtx<'_>,
    sources: &[ActionSource],
    tick: usize,
    is_down: bool,
    ts: &mut TickState<'_>,
) -> Result<(), BidiError> {
    let mods = modifiers_mask(ts.pressed_keys);
    let mut items = Vec::new();
    for src in sources {
        if src.kind != SourceKind::Pointer(PointerType::Touch) {
            continue;
        }
        match (is_down, src.steps.get(tick)) {
            (true, Some(ActionStep::PointerDown { button, props })) => {
                let (ptr_id, px, py, newly_pressed) = {
                    let ps = ts.state.ensure_pointer(&src.id, PointerType::Touch);
                    let newly = !ps.pressed_buttons.contains(button);
                    if newly {
                        ps.pressed_buttons.push(*button);
                    }
                    (ps.pointer_id, ps.x, ps.y, newly)
                };
                if newly_pressed {
                    ts.state.press_order.push((src.id.clone(), *button));
                }
                if !ts.pressed_buttons.contains(button) {
                    ts.pressed_buttons.push(*button);
                }
                let init = pointer_props_json(
                    "touch",
                    ptr_id,
                    (px, py),
                    (*button as i32, 1),
                    mods,
                    *props,
                    0.5,
                );
                items.push(TouchBatchItem {
                    pointer_id: ptr_id,
                    x: px,
                    y: py,
                    init,
                });
            }
            (false, Some(ActionStep::PointerUp { button })) => {
                let (ptr_id, px, py) = {
                    let ps = ts.state.ensure_pointer(&src.id, PointerType::Touch);
                    ps.pressed_buttons.retain(|b| b != button);
                    (ps.pointer_id, ps.x, ps.y)
                };
                ts.state
                    .press_order
                    .retain(|(id, b)| !(id == &src.id && b == button));
                let init = pointer_props_json(
                    "touch",
                    ptr_id,
                    (px, py),
                    (*button as i32, 0),
                    mods,
                    PointerProps::default(),
                    0.0,
                );
                items.push(TouchBatchItem {
                    pointer_id: ptr_id,
                    x: px,
                    y: py,
                    init,
                });
            }
            _ => {}
        }
    }
    if !is_down {
        ts.state.recompute_pressed_buttons(ts.pressed_buttons);
    }
    dispatch_touch_batch_js(ec, if is_down { "down" } else { "up" }, &items, mods).await
}

async fn exec_non_touch_pointer_down(
    ec: &ExecCtx<'_>,
    src_id: &str,
    pt: PointerType,
    btn_props: (u32, PointerProps),
    ts: &mut TickState<'_>,
) -> Result<(), BidiError> {
    let (button, props) = btn_props;
    let geom = query_ctx_geom(ec).await?;
    let ps = ts.state.ensure_pointer(src_id, pt);
    let (px, py, pid) = (ps.x, ps.y, ps.pointer_id);
    let same_pos = (px - ps.last_down_xy.0).abs() <= 4.0 && (py - ps.last_down_xy.1).abs() <= 4.0;
    let within_dbl = ps
        .last_down_time
        .is_some_and(|t| t.elapsed() < Duration::from_millis(DBLCLICK_INTERVAL_MS));
    ps.click_count = if ps.last_down_button == Some(button) && same_pos && within_dbl {
        ps.click_count + 1
    } else {
        1
    };
    ps.last_down_time = Some(Instant::now());
    ps.last_down_xy = (px, py);
    ps.last_down_button = Some(button);
    let click_count = ps.click_count;
    if !ps.pressed_buttons.contains(&button) {
        ps.pressed_buttons.push(button);
        ts.state.press_order.push((src_id.to_string(), button));
    }
    if !ts.pressed_buttons.contains(&button) {
        ts.pressed_buttons.push(button);
    }
    let (mods, btns) = (
        modifiers_mask(ts.pressed_keys),
        buttons_mask(ts.pressed_buttons),
    );
    if pt == PointerType::Pen {
        let over = pointer_props_json(
            "pen",
            pid,
            (px, py),
            (-1, 0),
            mods,
            PointerProps::default(),
            0.0,
        );
        let down = pointer_props_json(
            "pen",
            pid,
            (px, py),
            (button as i32, btns),
            mods,
            props,
            0.5,
        );
        dispatch_pen_js(
            ec,
            &[
                ("pointerover", over.clone()),
                ("pointerenter", over),
                ("pointerdown", down),
            ],
            (px, py),
        )
        .await
    } else {
        dispatch_mouse(
            ec,
            NativeMouseKind::Down,
            (geom.ox + px, geom.oy + py),
            (button, btns),
            (click_count, mods as u64),
        )
        .await?;
        let mac_ctrl = cfg!(target_os = "macos") && button == 0 && (mods & 2) != 0;
        if button == 2 || mac_ctrl {
            dispatch_contextmenu_js(ec, (px, py), (button, btns), mods, mac_ctrl).await?;
        }
        Ok(())
    }
}

async fn exec_non_touch_pointer_up(
    ec: &ExecCtx<'_>,
    src_id: &str,
    pt: PointerType,
    button: u32,
    ts: &mut TickState<'_>,
) -> Result<(), BidiError> {
    let geom = query_ctx_geom(ec).await?;
    let ps = ts.state.ensure_pointer(src_id, pt);
    let (px, py, pid, click_count) = (ps.x, ps.y, ps.pointer_id, ps.click_count);
    ps.pressed_buttons.retain(|b| *b != button);
    ts.state
        .press_order
        .retain(|(id, b)| !(id == src_id && *b == button));
    ts.state.recompute_pressed_buttons(ts.pressed_buttons);
    let (mods, btns) = (
        modifiers_mask(ts.pressed_keys),
        buttons_mask(ts.pressed_buttons),
    );
    if pt == PointerType::Pen {
        let up = pointer_props_json(
            "pen",
            pid,
            (px, py),
            (button as i32, btns),
            mods,
            PointerProps::default(),
            0.0,
        );
        dispatch_pen_js(ec, &[("pointerup", up)], (px, py)).await
    } else {
        dispatch_mouse(
            ec,
            NativeMouseKind::Up,
            (geom.ox + px, geom.oy + py),
            (button, btns),
            (click_count.max(1), mods as u64),
        )
        .await?;
        let mac_ctrl = cfg!(target_os = "macos") && (mods & 2) != 0;
        if button == 0 && click_count == 3 && !mac_ctrl {
            select_block_for_tripleclick_js(ec, (px, py)).await?;
        }
        Ok(())
    }
}

async fn run_interpolated_tick(
    ec: &ExecCtx<'_>,
    mut interp: Vec<InterpAction>,
    max_tick_sleep: u64,
    ts: &mut TickState<'_>,
) -> Result<(), BidiError> {
    let max_dur = interp
        .iter()
        .map(|a| match a {
            InterpAction::PointerMove { duration, .. }
            | InterpAction::WheelScroll { duration, .. } => *duration,
        })
        .max()
        .unwrap_or(0);
    let steps = (max_dur / 40).clamp(2, 10) as usize;
    let tick_start = Instant::now();
    for step_idx in 1..=steps {
        let frac = (step_idx as f64) / (steps as f64);
        let mods = modifiers_mask(ts.pressed_keys);
        for item in &mut interp {
            match item {
                InterpAction::PointerMove {
                    src_id,
                    pt,
                    geom,
                    start,
                    target,
                    duration,
                    props,
                } => {
                    let af = if step_idx == steps || *duration == 0 {
                        1.0
                    } else {
                        ((frac * max_dur as f64) / (*duration as f64)).min(1.0)
                    };
                    let xy = (
                        start.0 + (target.0 - start.0) * af,
                        start.1 + (target.1 - start.1) * af,
                    );
                    dispatch_pointer_move_at(ec, ts, (src_id, *pt, *geom, xy, *props)).await?;
                }
                InterpAction::WheelScroll {
                    geom,
                    xy,
                    delta,
                    prev,
                    duration,
                } => {
                    let af = if step_idx == steps || *duration == 0 {
                        1.0
                    } else {
                        ((frac * max_dur as f64) / (*duration as f64)).min(1.0)
                    };
                    let cur = (
                        ((delta.0 as f64) * af).round() as i64,
                        ((delta.1 as f64) * af).round() as i64,
                    );
                    let step_d = (cur.0 - prev.0, cur.1 - prev.1);
                    *prev = cur;
                    if step_d.0 != 0 || step_d.1 != 0 {
                        dispatch_wheel_step(ec, *geom, *xy, step_d, mods).await?;
                    }
                }
            }
        }
        if step_idx < steps {
            let target_ms = (max_dur * step_idx as u64) / steps as u64;
            let elapsed_ms = tick_start.elapsed().as_millis() as u64;
            if target_ms > elapsed_ms {
                tokio::time::sleep(Duration::from_millis(target_ms - elapsed_ms)).await;
            }
        }
    }
    let elapsed_ms = tick_start.elapsed().as_millis() as u64;
    if max_tick_sleep > elapsed_ms {
        tokio::time::sleep(Duration::from_millis(max_tick_sleep - elapsed_ms)).await;
    }
    Ok(())
}

async fn execute_tick(
    ec: &ExecCtx<'_>,
    sources: &[ActionSource],
    tick: usize,
    ts: &mut TickState<'_>,
) -> Result<(), BidiError> {
    let max_tick_sleep = sources
        .iter()
        .filter_map(|s| s.steps.get(tick))
        .map(|st| match st {
            ActionStep::Pause(d)
            | ActionStep::PointerMove { duration: d, .. }
            | ActionStep::WheelScroll { duration: d, .. } => *d,
            _ => 0,
        })
        .max()
        .unwrap_or(0)
        .min(MAX_TICK_SLEEP_MS);

    let (mut touch_downs_done, mut touch_ups_done) = (false, false);
    let mut interp: Vec<InterpAction> = Vec::new();

    for src in sources {
        let Some(step) = src.steps.get(tick) else {
            continue;
        };
        match step {
            ActionStep::Pause(_) => {}
            ActionStep::KeyDown(v) => {
                let repeat = ts.pressed_keys.iter().any(|k| k == v);
                if !repeat {
                    ts.pressed_keys.push(v.clone());
                }
                let mods = modifiers_mask(ts.pressed_keys);
                dispatch_key_step(
                    ec,
                    NativeKeyKind::KeyDown,
                    v,
                    mods,
                    repeat,
                    &mut ts.state.clipboard,
                )
                .await?;
            }
            ActionStep::KeyUp(v) => {
                if ts.pressed_keys.iter().any(|k| k == v) {
                    ts.pressed_keys.retain(|k| k != v);
                    let mods = modifiers_mask(ts.pressed_keys);
                    dispatch_key_step(
                        ec,
                        NativeKeyKind::KeyUp,
                        v,
                        mods,
                        false,
                        &mut ts.state.clipboard,
                    )
                    .await?;
                }
            }
            ActionStep::PointerDown { button, props } => {
                let SourceKind::Pointer(pt) = src.kind else {
                    continue;
                };
                if pt == PointerType::Touch {
                    if !touch_downs_done {
                        touch_downs_done = true;
                        exec_touch_tick_batch(ec, sources, tick, true, ts).await?;
                    }
                } else {
                    exec_non_touch_pointer_down(ec, &src.id, pt, (*button, *props), ts).await?;
                }
            }
            ActionStep::PointerUp { button } => {
                let SourceKind::Pointer(pt) = src.kind else {
                    continue;
                };
                if pt == PointerType::Touch {
                    if !touch_ups_done {
                        touch_ups_done = true;
                        exec_touch_tick_batch(ec, sources, tick, false, ts).await?;
                    }
                } else {
                    exec_non_touch_pointer_up(ec, &src.id, pt, *button, ts).await?;
                }
            }
            ActionStep::PointerMove {
                x,
                y,
                duration,
                origin,
                props,
            } => {
                let SourceKind::Pointer(pt) = src.kind else {
                    continue;
                };
                let cur_xy = {
                    let ps = ts.state.ensure_pointer(&src.id, pt);
                    (ps.x, ps.y)
                };
                let (geom, tx, ty) = resolve_origin_point(ec, origin, cur_xy, (*x, *y)).await?;
                check_viewport_bounds(geom, tx, ty)?;
                if *duration > 0 {
                    interp.push(InterpAction::PointerMove {
                        src_id: src.id.clone(),
                        pt,
                        geom,
                        start: cur_xy,
                        target: (tx, ty),
                        duration: (*duration).min(MAX_TICK_SLEEP_MS),
                        props: *props,
                    });
                } else {
                    dispatch_pointer_move_at(ec, ts, (&src.id, pt, geom, (tx, ty), *props)).await?;
                }
            }
            ActionStep::WheelScroll {
                x,
                y,
                dx,
                dy,
                duration,
                origin,
            } => {
                let (geom, tx, ty) =
                    resolve_origin_point(ec, origin, (0.0, 0.0), (*x as f64, *y as f64)).await?;
                check_viewport_bounds(geom, tx, ty)?;
                if *duration > 0 {
                    interp.push(InterpAction::WheelScroll {
                        geom,
                        xy: (tx, ty),
                        delta: (*dx, *dy),
                        prev: (0, 0),
                        duration: (*duration).min(MAX_TICK_SLEEP_MS),
                    });
                } else {
                    let mods = modifiers_mask(ts.pressed_keys);
                    dispatch_wheel_step(ec, geom, (tx, ty), (*dx, *dy), mods).await?;
                }
            }
        }
    }

    if !interp.is_empty() {
        run_interpolated_tick(ec, interp, max_tick_sleep, ts).await
    } else {
        if max_tick_sleep > 0 {
            tokio::time::sleep(Duration::from_millis(max_tick_sleep)).await;
        }
        Ok(())
    }
}

pub(crate) async fn handle_perform_actions(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let context_id = params
        .get("context")
        .and_then(Value::as_str)
        .ok_or_else(|| BidiError::invalid_argument("missing required string 'context'"))?;
    let actions_val = params
        .get("actions")
        .ok_or_else(|| BidiError::invalid_argument("missing required 'actions' array"))?;
    let sources = parse_action_sources(actions_val)?;

    let ctx = resolve_context(hub, sid, context_id).await?;
    let (mut pressed_keys, mut pressed_buttons) = {
        let guard = hub.lock().await;
        let session = guard
            .sessions
            .get(sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        let slot = session.contexts.get(&ctx.top_context_id).ok_or_else(|| {
            BidiError::no_such_frame(format!("unknown browsing context: {context_id}"))
        })?;
        (slot.pressed_keys.clone(), slot.pressed_buttons.clone())
    };
    let mut state = load_ctx_state(sid, &ctx.context_id);
    let max_ticks = sources.iter().map(|s| s.steps.len()).max().unwrap_or(0);
    let ec = ExecCtx {
        hub,
        sid,
        ctx: &ctx,
    };
    let mut exec_res: Result<(), BidiError> = Ok(());

    for tick in 0..max_ticks {
        if tick > 0
            && let Err(e) = resolve_context(hub, sid, context_id).await
        {
            exec_res = Err(e);
            break;
        }
        let mut ts = TickState {
            state: &mut state,
            pressed_keys: &mut pressed_keys,
            pressed_buttons: &mut pressed_buttons,
        };
        if let Err(e) = execute_tick(&ec, &sources, tick, &mut ts).await {
            exec_res = Err(e);
            break;
        }
    }

    let live_sids: HashSet<String> = {
        let mut guard = hub.lock().await;
        if let Some(slot) = guard
            .sessions
            .get_mut(sid)
            .and_then(|s| s.contexts.get_mut(&ctx.top_context_id))
        {
            slot.pressed_keys = pressed_keys;
            slot.pressed_buttons = pressed_buttons;
        }
        guard.sessions.keys().cloned().collect()
    };
    save_ctx_state(sid, &ctx.context_id, state, &live_sids);

    exec_res?;
    Ok(json!({}))
}

pub(crate) async fn handle_release_actions(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let context_id = params
        .get("context")
        .and_then(Value::as_str)
        .ok_or_else(|| BidiError::invalid_argument("missing required string 'context'"))?;
    let ctx = resolve_context(hub, sid, context_id).await?;
    let (mut keys, mut buttons, live_sids) = {
        let mut guard = hub.lock().await;
        let session = guard
            .sessions
            .get_mut(sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        let slot = session
            .contexts
            .get_mut(&ctx.top_context_id)
            .ok_or_else(|| {
                BidiError::no_such_frame(format!("unknown browsing context: {context_id}"))
            })?;
        (
            std::mem::take(&mut slot.pressed_keys),
            std::mem::take(&mut slot.pressed_buttons),
            guard.sessions.keys().cloned().collect::<HashSet<_>>(),
        )
    };
    let mut state = take_ctx_state(sid, &ctx.context_id, &live_sids);
    let ec = ExecCtx {
        hub,
        sid,
        ctx: &ctx,
    };
    let geom = query_ctx_geom(&ec).await.unwrap_or(CtxGeom {
        ox: 0.0,
        oy: 0.0,
        vw: 1280.0,
        vh: 720.0,
    });

    while let Some((src_id, btn)) = state.press_order.pop() {
        let Some(ps) = state.pointers.get_mut(&src_id) else {
            continue;
        };
        let (pt, pid, px, py) = (ps.pointer_type, ps.pointer_id, ps.x, ps.y);
        ps.pressed_buttons.retain(|b| *b != btn);
        buttons.retain(|b| *b != btn);
        let mods = modifiers_mask(&keys);
        match pt {
            PointerType::Mouse => {
                let _ = dispatch_mouse(
                    &ec,
                    NativeMouseKind::Up,
                    (geom.ox + px, geom.oy + py),
                    (btn, buttons_mask(&buttons)),
                    (1, mods as u64),
                )
                .await;
            }
            PointerType::Pen => {
                let up = pointer_props_json(
                    "pen",
                    pid,
                    (px, py),
                    (btn as i32, 0),
                    mods,
                    PointerProps::default(),
                    0.0,
                );
                let _ = dispatch_pen_js(&ec, &[("pointerup", up)], (px, py)).await;
            }
            PointerType::Touch => {
                let init = pointer_props_json(
                    "touch",
                    pid,
                    (px, py),
                    (btn as i32, 0),
                    mods,
                    PointerProps::default(),
                    0.0,
                );
                let item = TouchBatchItem {
                    pointer_id: pid,
                    x: px,
                    y: py,
                    init,
                };
                let _ = dispatch_touch_batch_js(&ec, "up", &[item], mods).await;
            }
        }
    }
    while let Some(btn) = buttons.pop() {
        let _ = dispatch_mouse(
            &ec,
            NativeMouseKind::Up,
            (geom.ox, geom.oy),
            (btn, buttons_mask(&buttons)),
            (1, modifiers_mask(&keys) as u64),
        )
        .await;
    }
    let mut dummy_clip = String::new();
    while let Some(raw_key) = keys.pop() {
        let mods = modifiers_mask(&keys);
        let _ = dispatch_key_step(
            &ec,
            NativeKeyKind::KeyUp,
            &raw_key,
            mods,
            false,
            &mut dummy_clip,
        )
        .await;
    }
    Ok(json!({}))
}

// ---------------------------------------------------------------------------
// input.setFiles
// ---------------------------------------------------------------------------

pub(crate) async fn handle_set_files(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let context_id = params
        .get("context")
        .and_then(Value::as_str)
        .ok_or_else(|| BidiError::invalid_argument("missing required string 'context'"))?;
    let shared_id = params
        .get("element")
        .and_then(Value::as_object)
        .and_then(|e| e.get("sharedId"))
        .and_then(Value::as_str)
        .ok_or_else(|| BidiError::invalid_argument("missing element.sharedId string"))?;
    let raw_files = params
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| BidiError::invalid_argument("missing required 'files' array"))?;
    if raw_files.len() > MAX_FILE_INPUT_COUNT {
        return Err(BidiError::unable_to_set_file_input("too many files"));
    }
    let paths: Vec<String> = raw_files
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .ok_or_else(|| BidiError::invalid_argument("file path must be a string"))
        })
        .collect::<Result<_, _>>()?;

    let ctx = resolve_context(hub, sid, context_id).await?;
    let ec = ExecCtx {
        hub,
        sid,
        ctx: &ctx,
    };
    let (fid_lit, sid_lit) = (js_opt_str(ctx.frame_id.as_deref()), js_str(shared_id));
    let check_js = format!(
        "(function(){{{BIDI_SERIALIZE_HELPER_JS}var __fid={fid_lit};{JS_FRAME_AND_HIT_HELPERS}{JS_IS_DISABLED_HELPER}\
         var el=(__bidiWd&&__bidiWd.map&&__bidiWd.map[{sid_lit}])||null;\
         if(!el&&__tWin!==globalThis&&__tWin.__diting_cdp&&__tWin.__diting_cdp.wdReg&&__tWin.__diting_cdp.wdReg.map)\
           el=__tWin.__diting_cdp.wdReg.map[{sid_lit}]||null;\
         if(!el)return{{__err:'no_such_node'}};\
         if(el.nodeType!==1)return{{__err:'no_such_element'}};\
         if(el.tagName!=='INPUT'||(el.getAttribute('type')||'').toLowerCase()!=='file')return{{__err:'not_file'}};\
         if(__isFileInputDisabled(el))return{{__err:'disabled'}};\
         return{{multiple:!!el.multiple}};}})()"
    );
    let chk_val = eval_priv_json(&ec, check_js, 5_000).await?;
    if let Some(err) = chk_val.get("__err").and_then(Value::as_str) {
        return Err(map_set_files_js_err(err, context_id, shared_id));
    }
    if paths.len() > 1
        && !chk_val
            .get("multiple")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        return Err(BidiError::unable_to_set_file_input(
            "input does not accept multiple files",
        ));
    }

    let specs = tokio::task::spawn_blocking(move || read_file_specs(paths))
        .await
        .map_err(|e| BidiError::unknown_error(format!("file read task failed: {e}")))??;
    let specs_lit = serde_json::to_string(&specs).unwrap_or_else(|_| "[]".into());
    let apply_js = format!(
        "(function(){{{BIDI_SERIALIZE_HELPER_JS}var __fid={fid_lit};{JS_FRAME_AND_HIT_HELPERS}{JS_IS_DISABLED_HELPER}\
         var el=(__bidiWd&&__bidiWd.map&&__bidiWd.map[{sid_lit}])||null;\
         if(!el&&__tWin!==globalThis&&__tWin.__diting_cdp&&__tWin.__diting_cdp.wdReg&&__tWin.__diting_cdp.wdReg.map)\
           el=__tWin.__diting_cdp.wdReg.map[{sid_lit}]||null;\
         if(!el)return{{__err:'no_such_node'}};\
         if(el.nodeType!==1)return{{__err:'no_such_element'}};\
         if(el.tagName!=='INPUT'||(el.getAttribute('type')||'').toLowerCase()!=='file'||__isFileInputDisabled(el))return{{__err:'unable'}};\
         var specs={specs_lit},newPaths=specs.map(function(s){{return String(s.path||'');}});\
         var fpMap=__bidiWd.__filePaths||(__bidiWd.__filePaths=new WeakMap());\
         var curLen=el.files?el.files.length:0,prevPaths=curLen===0?[]:(fpMap.get(el)||null),same=false;\
         if(prevPaths&&prevPaths.length===newPaths.length){{\
           same=true;for(var k=0;k<newPaths.length;k++)if(prevPaths[k]!==newPaths[k]){{same=false;break;}}\
         }}\
         var EC=__tWin.Event||Event;\
         if(same){{el.dispatchEvent(__mk(new EC('cancel',{{bubbles:true,cancelable:false}})));return{{ok:true}};}}\
         var DTC=__tWin.DataTransfer||DataTransfer,FC=__tWin.File||File,U8=__tWin.Uint8Array||Uint8Array,dt=new DTC();\
         for(var i=0;i<specs.length;i++){{\
           var s=specs[i],bin=atob(s.content_base64||''),b=new U8(bin.length);\
           for(var j=0;j<bin.length;j++)b[j]=bin.charCodeAt(j);\
           var o={{type:String(s.mime||'')}};if(s.last_modified!=null)o.lastModified=Number(s.last_modified);\
           dt.items.add(new FC([b],String(s.name||'file'),o));\
         }}\
         el.files=dt.files;fpMap.set(el,newPaths);\
         el.dispatchEvent(__mk(new EC('input',{{bubbles:true,composed:true}})));\
         el.dispatchEvent(__mk(new EC('change',{{bubbles:true}})));\
         return{{ok:true}};}})()"
    );
    let (app, _, c2, _) = send_command(&ctx.engine_session, |reply| {
        SessionCommand::EvalRemotePrivileged {
            script: apply_js,
            await_promise: false,
            return_by_value: true,
            timeout_ms: Some(10_000),
            reply,
        }
    })
    .await
    .map_err(map_session_err_for_input)?;
    emit_console_calls(hub, sid, &ctx.context_id, c2).await;
    if let Some(exc) = app.exception {
        return Err(BidiError::unable_to_set_file_input(exc.text()));
    }
    if let Some(err) = app
        .info
        .value
        .as_ref()
        .and_then(|v| v.get("__err"))
        .and_then(Value::as_str)
    {
        return Err(map_set_files_js_err(err, context_id, shared_id));
    }
    Ok(json!({}))
}

fn map_set_files_js_err(err: &str, context_id: &str, shared_id: &str) -> BidiError {
    match err {
        "no_such_frame" => {
            BidiError::no_such_frame(format!("unknown browsing context: {context_id}"))
        }
        "no_such_node" => BidiError::no_such_node(format!("unknown element: {shared_id}")),
        "no_such_element" => BidiError::new(
            "no such element",
            format!("node is not an Element: {shared_id}"),
        ),
        "disabled" => BidiError::unable_to_set_file_input("file input is disabled"),
        "not_file" => BidiError::unable_to_set_file_input("element is not <input type=\"file\">"),
        _ => BidiError::unable_to_set_file_input("failed to set file input"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pua_key_mapping_and_modifier_masks() {
        let m1 = map_webdriver_key("\u{E006}", false);
        assert_eq!(
            (
                m1.key.as_str(),
                m1.code.as_str(),
                m1.location,
                m1.vk,
                m1.printable
            ),
            ("Enter", "Enter", 0, 13, false)
        );
        let m2 = map_webdriver_key("\u{E00D}", false);
        assert_eq!(
            (
                m2.key.as_str(),
                m2.code.as_str(),
                m2.location,
                m2.vk,
                m2.printable
            ),
            (" ", "Space", 0, 32, true)
        );
        let m3 = map_webdriver_key("\u{E012}", false);
        assert_eq!(
            (
                m3.key.as_str(),
                m3.code.as_str(),
                m3.location,
                m3.vk,
                m3.printable
            ),
            ("ArrowLeft", "ArrowLeft", 0, 37, false)
        );
        let m4 = map_webdriver_key("a", false);
        assert_eq!(
            (
                m4.key.as_str(),
                m4.code.as_str(),
                m4.location,
                m4.vk,
                m4.printable
            ),
            ("a", "KeyA", 0, 65, true)
        );
        let m5 = map_webdriver_key("\u{E03C}", false);
        assert_eq!(
            (
                m5.key.as_str(),
                m5.code.as_str(),
                m5.location,
                m5.vk,
                m5.printable
            ),
            ("F12", "F12", 0, 123, false)
        );

        assert_eq!(
            modifiers_mask(&["\u{E009}".into(), "\u{E008}".into()]),
            2 | 8
        );
        assert_eq!(buttons_mask(&[0, 2]), 1 | 2);
    }

    #[test]
    fn parse_action_sources_validates_types_and_rejects_bad_inputs() {
        let ok = parse_action_sources(&json!([
            {
                "type": "key",
                "id": "kbd",
                "actions": [
                    { "type": "keyDown", "value": "a" },
                    { "type": "pause", "duration": 10 },
                    { "type": "keyUp", "value": "a" }
                ]
            },
            {
                "type": "pointer",
                "id": "mouse",
                "parameters": { "pointerType": "mouse" },
                "actions": [
                    { "type": "pointerMove", "x": 10, "y": 20, "origin": "viewport" },
                    { "type": "pointerDown", "button": 0 },
                    { "type": "pointerUp", "button": 0 }
                ]
            },
            {
                "type": "wheel",
                "id": "whl",
                "actions": [
                    { "type": "scroll", "x": 0, "y": 0, "deltaX": 0, "deltaY": 120 }
                ]
            }
        ]));
        assert_eq!(ok.unwrap().len(), 3);

        assert_eq!(
            parse_action_sources(&json!([{
                "type": "none",
                "id": "n",
                "actions": [{ "type": "pause", "duration": -1 }]
            }]))
            .unwrap_err()
            .error,
            "invalid argument"
        );
        assert_eq!(
            parse_action_sources(&json!([{
                "type": "key",
                "id": "k",
                "actions": [{ "type": "keyDown", "value": "ab" }]
            }]))
            .unwrap_err()
            .error,
            "invalid argument"
        );
        assert_eq!(
            parse_action_sources(&json!([{ "type": "gamepad", "id": "g", "actions": [] }]))
                .unwrap_err()
                .error,
            "invalid argument"
        );
        assert_eq!(
            parse_action_sources(&json!([{
                "type": "wheel",
                "id": "w",
                "actions": [{ "type": "scroll", "x": 0, "y": 0, "deltaX": 0, "deltaY": 10, "origin": "pointer" }]
            }]))
            .unwrap_err()
            .error,
            "invalid argument"
        );
    }
}
