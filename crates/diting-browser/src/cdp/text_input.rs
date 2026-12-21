//! Native-fidelity `Input.dispatchKeyEvent` and `Input.insertText` editing
//! pipeline: shadow/iframe active-element resolution, trusted `beforeinput` +
//! legacy `textInput` (`TextEvent`) + target revalidation + `maxLength` +
//! `input` dispatch, resilient against author constructor poisoning.

use serde_json::Value;

use super::params::{invalid, kinds, optional_integer, optional_string, string, Kind};
use super::Failure;

const KEY_UNREAD: &[(&str, Kind)] = &[
    ("timestamp", Kind::Number),
    ("unmodifiedText", Kind::Text),
    ("keyIdentifier", Kind::Text),
    ("code", Kind::Text),
    ("nativeVirtualKeyCode", Kind::Integer),
    ("autoRepeat", Kind::Bool),
    ("isKeypad", Kind::Bool),
    ("isSystemKey", Kind::Bool),
    ("location", Kind::Integer),
    ("commands", Kind::Texts),
];

/// Document-start helper that captures pristine `TextEvent.prototype`,
/// `UIEvent`, `InputEvent`, `KeyboardEvent`, and `EventTarget.prototype.dispatchEvent`
/// per `Window` (including dynamically attached iframes) before author scripts
/// can overwrite them.
pub(super) const TEXT_INPUT_NATIVES_JS: &str = r#"(function(){
if (globalThis.__diting_ti_cap) return;
var map = new WeakMap();
function capWin(w) {
  if (!w || map.has(w)) return;
  try {
    var teProto = w.TextEvent ? w.TextEvent.prototype : null;
    if (!teProto && w.document && typeof w.document.createEvent === 'function') {
      try { teProto = Object.getPrototypeOf(w.document.createEvent('TextEvent')); } catch (e) {}
    }
    map.set(w, {
      TextEventProto: teProto,
      UIEvent: w.UIEvent,
      InputEvent: w.InputEvent,
      KeyboardEvent: w.KeyboardEvent,
      Event: w.Event,
      dispatchEvent: w.EventTarget ? w.EventTarget.prototype.dispatchEvent : EventTarget.prototype.dispatchEvent,
      inputValSet: w.HTMLInputElement ? Object.getOwnPropertyDescriptor(w.HTMLInputElement.prototype, 'value')?.set : null,
      textareaValSet: w.HTMLTextAreaElement ? Object.getOwnPropertyDescriptor(w.HTMLTextAreaElement.prototype, 'value')?.set : null,
    });
  } catch (e) {}
}
capWin(window);
globalThis.__diting_ti_cap = function(w) {
  w = w || window;
  if (!map.has(w)) capWin(w);
  return map.get(w) || map.get(window);
};
try {
  var origFocus = HTMLElement.prototype.focus;
  if (typeof origFocus === 'function') {
    HTMLElement.prototype.focus = function() {
      try {
        globalThis.__diting_ti_focused = this;
        var d = this && this.ownerDocument;
        if (d) {
          var w = d.defaultView;
          if (!w && d !== document) {
            var fs = document.querySelectorAll('iframe');
            for (var i = 0; i < fs.length; i++) {
              if (fs[i].contentDocument === d || fs[i]._iframeDoc === d) {
                w = fs[i].contentWindow || fs[i]._iframeWin;
                break;
              }
            }
          }
          if (w) capWin(w);
        }
      } catch (e) {}
      return origFocus.apply(this, arguments);
    };
  }
} catch (e) {}
})();"#;

/// Shared JS runtime helpers inlined into every `Input.dispatchKeyEvent` and
/// `Input.insertText` script.
const TI_HELPERS: &str = r#"
function __tiNatives(w) {
  if (globalThis.__diting_ti_cap) {
    var c = globalThis.__diting_ti_cap(w);
    if (c) return c;
  }
  var teProto = null;
  try { teProto = w.TextEvent ? w.TextEvent.prototype : null; } catch (e) {}
  return {
    TextEventProto: teProto,
    UIEvent: w.UIEvent || UIEvent,
    InputEvent: w.InputEvent || InputEvent,
    KeyboardEvent: w.KeyboardEvent || KeyboardEvent,
    Event: w.Event || Event,
    dispatchEvent: (w.EventTarget && w.EventTarget.prototype.dispatchEvent) || EventTarget.prototype.dispatchEvent,
    inputValSet: w.HTMLInputElement ? Object.getOwnPropertyDescriptor(w.HTMLInputElement.prototype, 'value')?.set : null,
    textareaValSet: w.HTMLTextAreaElement ? Object.getOwnPropertyDescriptor(w.HTMLTextAreaElement.prototype, 'value')?.set : null,
  };
}
function __tiIframeH(el) {
  return (el && globalThis.__diting_cdp && typeof globalThis.__diting_cdp.iframeHandles === 'function')
    ? globalThis.__diting_cdp.iframeHandles(el)
    : null;
}
function __tiResolveActive() {
  var doc = document;
  var frame = null;
  var el = doc.activeElement;
  var guard = 0;
  while (el && ++guard < 64) {
    if (el.shadowRoot && el.shadowRoot.activeElement) {
      el = el.shadowRoot.activeElement;
    } else if (el.tagName === 'IFRAME') {
      var __h = __tiIframeH(el);
      var __id = el.contentDocument || (__h && __h.doc);
      if (!__id) break;
      frame = el;
      doc = __id;
      el = doc.activeElement;
    } else {
      break;
    }
  }
  var tracked = globalThis.__diting_ti_focused;
  if (tracked && tracked.isConnected && tracked.ownerDocument && tracked.ownerDocument !== document) {
    var iframes = document.querySelectorAll('iframe');
    for (var j = 0; j < iframes.length; j++) {
      var __hj = __tiIframeH(iframes[j]);
      var idoc = iframes[j].contentDocument || (__hj && __hj.doc);
      if (idoc === tracked.ownerDocument) {
        var iwin = idoc.defaultView || iframes[j].contentWindow || (__hj && __hj.win) || window;
        return { el: tracked, doc: idoc, win: iwin, frame: iframes[j] };
      }
    }
  }
  if (!frame && (!el || el === document.body || el === document.documentElement)) {
    var iframes2 = document.querySelectorAll('iframe');
    for (var i = 0; i < iframes2.length; i++) {
      try {
        var __hi = __tiIframeH(iframes2[i]);
        var idoc2 = iframes2[i].contentDocument || (__hi && __hi.doc);
        if (idoc2 && idoc2.activeElement && idoc2.activeElement !== idoc2.body && idoc2.activeElement !== idoc2.documentElement) {
          frame = iframes2[i];
          doc = idoc2;
          el = idoc2.activeElement;
          var sguard = 0;
          while (el && el.shadowRoot && el.shadowRoot.activeElement && ++sguard < 64) el = el.shadowRoot.activeElement;
          break;
        }
      } catch (e) {}
    }
  }
  var __hf = __tiIframeH(frame);
  var win = (doc && doc.defaultView) || (frame && (frame.contentWindow || (__hf && __hf.win))) || window;
  return { el: el, doc: doc, win: win, frame: frame };
}
function __tiDispatch(target, ev, nat) {
  if (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.markTrusted === 'function') {
    try { globalThis.__diting_cdp.markTrusted(ev); } catch (e) {}
  }
  try {
    var w = target && target.ownerDocument && target.ownerDocument.defaultView;
    if (w && w !== globalThis && w.__diting_cdp && typeof w.__diting_cdp.markTrusted === 'function') {
      w.__diting_cdp.markTrusted(ev);
    }
  } catch (e) {}
  return nat.dispatchEvent.call(target, ev);
}
function __tiMakeTextEvent(win, nat, data) {
  var ev = new nat.UIEvent('textInput', { bubbles: true, cancelable: true, composed: true, view: win, detail: 0 });
  if (nat.TextEventProto) {
    try { Object.setPrototypeOf(ev, nat.TextEventProto); } catch (e) {}
  }
  try { Object.defineProperty(ev, 'data', { value: data, configurable: true }); } catch (e) {}
  try { Object.defineProperty(ev, 'view', { value: win, configurable: true }); } catch (e) {}
  try { Object.defineProperty(ev, 'detail', { value: 0, configurable: true }); } catch (e) {}
  return ev;
}
function __tiMakeInputEvent(nat, type, inputType, data, cancelable) {
  var ev;
  try {
    ev = new nat.InputEvent(type, {
      bubbles: true,
      cancelable: !!cancelable,
      composed: true,
      inputType: inputType,
      data: data === undefined ? null : data,
    });
  } catch (e) {
    ev = new nat.Event(type, { bubbles: true, cancelable: !!cancelable, composed: true });
    try { Object.defineProperty(ev, 'inputType', { value: inputType, configurable: true }); } catch (e2) {}
    try { Object.defineProperty(ev, 'data', { value: data === undefined ? null : data, configurable: true }); } catch (e2) {}
  }
  return ev;
}
function __tiIsTextControl(el) {
  if (!el || el.nodeType !== 1) return false;
  if (el.tagName === 'TEXTAREA') return true;
  if (el.tagName === 'INPUT') {
    var t = (el.getAttribute('type') || 'text').toLowerCase();
    return t !== 'button' && t !== 'checkbox' && t !== 'radio' && t !== 'submit' && t !== 'reset' && t !== 'file' && t !== 'image' && t !== 'hidden' && t !== 'range' && t !== 'color';
  }
  return false;
}
function __tiIsEditableTarget(el) {
  return __tiIsTextControl(el) || !!(el && el.isContentEditable);
}
function __tiStillLive(el, origDoc, frame) {
  if (!el || !el.isConnected) return false;
  if (el.ownerDocument !== origDoc) return false;
  if (frame && !frame.isConnected) return false;
  if (__tiIsTextControl(el)) return !el.disabled && !el.readOnly;
  return !!el.isContentEditable;
}
function __tiSetControlVal(el, nat, next) {
  var setter = el.tagName === 'TEXTAREA' ? nat.textareaValSet : nat.inputValSet;
  if (setter) setter.call(el, next);
  else el.value = next;
}
function __tiRunTextInsert(text, fromInsertText, isEnter) {
  var ctx = __tiResolveActive();
  var el = ctx.el;
  var doc = ctx.doc;
  var win = ctx.win;
  var frame = ctx.frame;
  if (!el || el === doc.body || el === doc.documentElement) return;
  if (!__tiIsEditableTarget(el)) return;
  var nat = __tiNatives(win);
  var isCtrl = __tiIsTextControl(el);
  if (isEnter) {
    if (el.tagName === 'INPUT') return;
    var enterInputType = el.tagName === 'TEXTAREA' ? 'insertLineBreak' : 'insertParagraph';
    var biEnter = __tiMakeInputEvent(nat, 'beforeinput', enterInputType, null, true);
    if (!__tiDispatch(el, biEnter, nat)) return;
    if (!__tiStillLive(el, doc, frame)) return;
    var tiEnter = __tiMakeTextEvent(win, nat, '\n');
    if (!__tiDispatch(el, tiEnter, nat)) return;
    if (!__tiStillLive(el, doc, frame)) return;
    if (el.tagName === 'TEXTAREA') {
      var s0 = el.selectionStart == null ? el.value.length : el.selectionStart;
      var e0 = el.selectionEnd == null ? s0 : el.selectionEnd;
      var next0 = el.value.slice(0, s0) + '\n' + el.value.slice(e0);
      __tiSetControlVal(el, nat, next0);
      var markFn0 = (win && win.__diting_cdp && win.__diting_cdp.markUserEdit) || (globalThis.__diting_cdp && globalThis.__diting_cdp.markUserEdit);
      if (typeof markFn0 === 'function') { try { markFn0(el, next0); } catch (err) {} }
      try { el.setSelectionRange(s0 + 1, s0 + 1); } catch (err) {}
    } else {
      try { doc.execCommand('insertParagraph', false, null); } catch (err) { el.textContent = (el.textContent || '') + '\n'; }
    }
    var inEnter = __tiMakeInputEvent(nat, 'input', enterInputType, null, false);
    __tiDispatch(el, inEnter, nat);
    return;
  }
  if (el.tagName === 'INPUT') {
    text = text.replace(/[\r\n]/g, '');
    if (!text) return;
  } else if (el.tagName === 'TEXTAREA') {
    text = text.replace(/\r\n?/g, '\n');
  }
  if (!text) return;
  var wasReadonly = isCtrl && !!el.readOnly;
  var bi = __tiMakeInputEvent(nat, 'beforeinput', 'insertText', text, true);
  if (!__tiDispatch(el, bi, nat)) return;
  if (fromInsertText) {
    var postBi = __tiResolveActive();
    if (postBi.el && postBi.el !== el && __tiIsEditableTarget(postBi.el)) {
      el = postBi.el;
      doc = postBi.doc;
      win = postBi.win;
      frame = postBi.frame;
      nat = __tiNatives(win);
      isCtrl = __tiIsTextControl(el);
      wasReadonly = isCtrl && !!el.readOnly;
    }
  }
  if (!wasReadonly && !__tiStillLive(el, doc, frame)) return;
  if (wasReadonly && (!el.isConnected || el.ownerDocument !== doc || (frame && !frame.isConnected))) return;
  var preVal = isCtrl ? el.value : null;
  var preStart = isCtrl ? (el.selectionStart == null ? el.value.length : el.selectionStart) : 0;
  var preEnd = isCtrl ? (el.selectionEnd == null ? preStart : el.selectionEnd) : 0;
  var ti = __tiMakeTextEvent(win, nat, text);
  if (!__tiDispatch(el, ti, nat)) return;
  if (wasReadonly) return;
  var editEl = el;
  var editDoc = doc;
  var editWin = win;
  var editFrame = frame;
  var editNat = nat;
  if (!isCtrl) {
    var postTi = __tiResolveActive();
    if (postTi.el && postTi.el !== el && __tiIsEditableTarget(postTi.el)) {
      editEl = postTi.el;
      editDoc = postTi.doc;
      editWin = postTi.win;
      editFrame = postTi.frame;
      editNat = __tiNatives(editWin);
    }
  }
  if (!__tiStillLive(editEl, editDoc, editFrame)) return;
  if (__tiIsTextControl(editEl)) {
    var curVal = editEl.value;
    var s = editEl.selectionStart == null ? curVal.length : editEl.selectionStart;
    var e = editEl.selectionEnd == null ? s : editEl.selectionEnd;
    var selChangedInTi = (editEl === el) && (curVal !== preVal || s !== preStart || e !== preEnd);
    var ins = text;
    if (typeof editEl.maxLength === 'number' && editEl.maxLength >= 0) {
      var avail = Math.max(0, editEl.maxLength - (curVal.length - (e - s)));
      if (avail < ins.length && avail > 0) {
        var hi = ins.charCodeAt(avail - 1);
        var lo = ins.charCodeAt(avail);
        if (hi >= 0xD800 && hi <= 0xDBFF && lo >= 0xDC00 && lo <= 0xDFFF) {
          avail -= 1;
        }
      }
      ins = ins.slice(0, avail);
    }
    var next = curVal.slice(0, s) + ins + curVal.slice(e);
    __tiSetControlVal(editEl, editNat, next);
    var markFn = (editWin && editWin.__diting_cdp && editWin.__diting_cdp.markUserEdit) || (globalThis.__diting_cdp && globalThis.__diting_cdp.markUserEdit);
    if (typeof markFn === 'function') { try { markFn(editEl, next); } catch (err) {} }
    var caret = (fromInsertText && selChangedInTi) ? s : (s + ins.length);
    try { editEl.setSelectionRange(caret, caret); } catch (err) {}
    if (editEl === el && editDoc.activeElement !== editEl) {
      try { editEl.focus(); } catch (err) {}
    }
    var inEv = __tiMakeInputEvent(editNat, 'input', 'insertText', ins, false);
    __tiDispatch(editEl, inEv, editNat);
  } else if (editEl.isContentEditable) {
    var inserted = false;
    try {
      var sel = editWin.getSelection && editWin.getSelection();
      if (sel && sel.rangeCount > 0 && editEl.contains(sel.anchorNode)) {
        var r = sel.getRangeAt(0);
        r.deleteContents();
        var tn = editDoc.createTextNode(text);
        r.insertNode(tn);
        r.setStartAfter(tn);
        r.collapse(true);
        sel.removeAllRanges();
        sel.addRange(r);
        inserted = true;
      }
    } catch (err) {}
    if (!inserted) {
      editEl.textContent = (editEl.textContent || '') + text;
    }
    var inCe = __tiMakeInputEvent(editNat, 'input', 'insertText', text, false);
    __tiDispatch(editEl, inCe, editNat);
  }
}
"#;

pub(super) fn insert_text_script(params: &Value) -> Result<Option<String>, Failure> {
    let text = string(params, "text")?;
    if text.is_empty() {
        return Ok(None);
    }
    let literal = serde_json::to_string(text).map_err(|err| err.to_string())?;
    Ok(Some(format!(
        "(function(){{{TI_HELPERS}__tiRunTextInsert({literal}, true, false);}})()"
    )))
}

pub(super) fn key_event_script(params: &Value) -> Result<Option<String>, Failure> {
    let kind = string(params, "type")?;
    let raw_key = optional_string(params, "key")?.unwrap_or("");
    let code = optional_string(params, "code")?.unwrap_or("");
    let text = optional_string(params, "text")?.unwrap_or("");
    let modifiers = optional_integer(params, "modifiers")?.unwrap_or(0);
    let vk = optional_integer(params, "windowsVirtualKeyCode")?.unwrap_or(0);
    kinds(params, KEY_UNREAD)?;
    if !matches!(kind, "keyDown" | "rawKeyDown" | "keyUp" | "char") {
        return Err(invalid(&format!("Unexpected event type '{kind}'")));
    }
    let key = if raw_key == "\r" { "Enter" } else { raw_key };
    let key_lit = serde_json::to_string(key).map_err(|err| err.to_string())?;
    let code_lit = serde_json::to_string(code).map_err(|err| err.to_string())?;
    let press_code = if key == "Enter" || text == "\r" || text == "\n" {
        13
    } else {
        text.chars()
            .next()
            .map(|c| c as i64)
            .or_else(|| (key.chars().count() == 1).then(|| key.chars().next().unwrap() as i64))
            .unwrap_or(vk)
    };
    let dispatch = |event: &str| {
        let (key_code, char_code) = if event == "keypress" {
            (press_code, press_code)
        } else {
            (vk, 0)
        };
        let which = if event == "keypress" {
            press_code
        } else {
            key_code
        };
        format!(
            "var __ctx = __tiResolveActive();\
             var __t = __ctx.el || __ctx.doc.body || __ctx.doc.documentElement;\
             var __nat = __tiNatives(__ctx.win);\
             var ev = new __nat.KeyboardEvent('{event}', {{key: {key_lit}, code: {code_lit}, bubbles: true, cancelable: true, composed: true, view: __ctx.win, altKey: {}, ctrlKey: {}, metaKey: {}, shiftKey: {}, keyCode: {key_code}, charCode: {char_code}, which: {which}}});\
             var __ok = __t ? __tiDispatch(__t, ev, __nat) : true;",
            modifiers & 1 != 0,
            modifiers & 2 != 0,
            modifiers & 4 != 0,
            modifiers & 8 != 0,
        )
    };
    let select_all = "(function(){var ctx=__tiResolveActive();var el=ctx.el;if(!el)return;if(el.tagName==='INPUT'||el.tagName==='TEXTAREA'){try{el.setSelectionRange(0,el.value.length);}catch(e){}}else if(el.isContentEditable){var r=ctx.doc.createRange();r.selectNodeContents(el);var s=ctx.win.getSelection();if(s){s.removeAllRanges();s.addRange(r);}}})();";
    let do_backspace = "(function(){\
        var ctx=__tiResolveActive();var el=ctx.el;if(!el||(el.tagName!=='INPUT'&&el.tagName!=='TEXTAREA'))return;\
        if(el.readOnly||el.disabled)return;\
        var nat=__tiNatives(ctx.win);\
        var s=el.selectionStart==null?el.value.length:el.selectionStart;\
        var e=el.selectionEnd==null?s:el.selectionEnd;\
        if(s===e&&s>0)s-=1;\
        if(s===e)return;\
        var bi=__tiMakeInputEvent(nat,'beforeinput','deleteContentBackward',null,true);\
        if(!__tiDispatch(el,bi,nat))return;\
        var next=el.value.slice(0,s)+el.value.slice(e);\
        __tiSetControlVal(el,nat,next);\
        var markB=(ctx.win&&ctx.win.__diting_cdp&&ctx.win.__diting_cdp.markUserEdit)||(globalThis.__diting_cdp&&globalThis.__diting_cdp.markUserEdit);\
        if(typeof markB==='function'){try{markB(el,next);}catch(err){}}\
        try{el.setSelectionRange(s,s);}catch(err){}\
        __tiDispatch(el,__tiMakeInputEvent(nat,'input','deleteContentBackward',null,false),nat);\
    })();";
    let do_delete = "(function(){\
        var ctx=__tiResolveActive();var el=ctx.el;if(!el||(el.tagName!=='INPUT'&&el.tagName!=='TEXTAREA'))return;\
        if(el.readOnly||el.disabled)return;\
        var nat=__tiNatives(ctx.win);\
        var s=el.selectionStart==null?el.value.length:el.selectionStart;\
        var e=el.selectionEnd==null?s:el.selectionEnd;\
        if(s===e&&e<el.value.length)e+=1;\
        if(s===e)return;\
        var bi=__tiMakeInputEvent(nat,'beforeinput','deleteContentForward',null,true);\
        if(!__tiDispatch(el,bi,nat))return;\
        var next=el.value.slice(0,s)+el.value.slice(e);\
        __tiSetControlVal(el,nat,next);\
        var markF=(ctx.win&&ctx.win.__diting_cdp&&ctx.win.__diting_cdp.markUserEdit)||(globalThis.__diting_cdp&&globalThis.__diting_cdp.markUserEdit);\
        if(typeof markF==='function'){try{markF(el,next);}catch(err){}}\
        try{el.setSelectionRange(s,s);}catch(err){}\
        __tiDispatch(el,__tiMakeInputEvent(nat,'input','deleteContentForward',null,false),nat);\
    })();";
    let submit_form = "(function(){\
        var ctx=__tiResolveActive();var el=ctx.el;\
        if(el&&el.tagName==='INPUT'&&el.form){\
            var t=(el.getAttribute('type')||'text').toLowerCase();\
            if(t!=='button'&&t!=='reset'){try{el.form.requestSubmit();}catch(err){}}\
        }\
    })();";
    let text_literal = serde_json::to_string(text).map_err(|err| err.to_string())?;
    let is_enter = key == "Enter" || text == "\r" || text == "\n";
    let commands: Vec<&str> = params
        .get("commands")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut script = format!("(function(){{{TI_HELPERS}");
    match kind {
        "keyUp" => {
            script.push_str(&dispatch("keyup"));
        }
        "rawKeyDown" => {
            script.push_str(&dispatch("keydown"));
            script.push_str("if (__ok) {");
            if (modifiers & 0b110 != 0 && key.eq_ignore_ascii_case("a"))
                || commands.contains(&"selectAll")
            {
                script.push_str(select_all);
            } else if (key == "Backspace" && modifiers & 0b111 == 0)
                || commands.contains(&"deleteBackward")
            {
                script.push_str(do_backspace);
            } else if (key == "Delete" && modifiers & 0b111 == 0)
                || commands.contains(&"deleteForward")
            {
                script.push_str(do_delete);
            }
            script.push('}');
        }
        "keyDown" => {
            script.push_str(&dispatch("keydown"));
            script.push_str("if (__ok) {");
            if (modifiers & 0b110 != 0 && key.eq_ignore_ascii_case("a"))
                || commands.contains(&"selectAll")
            {
                script.push_str(select_all);
            } else if (key == "Backspace" && modifiers & 0b111 == 0)
                || commands.contains(&"deleteBackward")
            {
                script.push_str(do_backspace);
            } else if (key == "Delete" && modifiers & 0b111 == 0)
                || commands.contains(&"deleteForward")
            {
                script.push_str(do_delete);
            } else if is_enter {
                script.push_str(&dispatch("keypress"));
                script.push_str("if (__ok) {");
                script.push_str("__tiRunTextInsert('\\n', false, true);");
                script.push_str(submit_form);
                script.push('}');
            } else if !text.is_empty() {
                script.push_str(&dispatch("keypress"));
                script.push_str("if (__ok) {");
                script.push_str(&format!("__tiRunTextInsert({text_literal}, false, false);"));
                script.push('}');
            }
            script.push('}');
        }
        _ => {
            // `char`: the press and the insertion, no keydown.
            script.push_str(&dispatch("keypress"));
            script.push_str("if (__ok) {");
            if is_enter {
                script.push_str("__tiRunTextInsert('\\n', false, true);");
                script.push_str(submit_form);
            } else if !text.is_empty() {
                script.push_str(&format!("__tiRunTextInsert({text_literal}, false, false);"));
            }
            script.push('}');
        }
    }
    script.push_str("})()");
    Ok(Some(script))
}
