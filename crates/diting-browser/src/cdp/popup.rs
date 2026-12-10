//! Script-initiated `window.open` / `window.close` / `window.open(url, '_self')`
//! bridge for CDP popup targets, child navigation, and self-close teardown.

use serde_json::{json, Value};

use super::page_side::CDP_EVENT_PREFIX;
use super::{info_of, new_id, Hub, Out, PageSlot, SharedHub, World};
use crate::session::{send_command, SessionCommand, SESSIONS};

/// Init script installed on every CDP page target so `window.open(...)` and
/// `window.close()` signal the CDP hub via the hidden `CDP_EVENT_PREFIX` channel.
pub(super) const POPUP_HOOK_JS: &str = r#"(function(){
if (globalThis.__diting_popup_hooked) return;
globalThis.__diting_popup_hooked = true;
try {
  var _b = new Set(Object.getOwnPropertyNames(globalThis));
  if (typeof Window === 'function' && Window.prototype) {
    Object.getOwnPropertyNames(Window.prototype).forEach(function(k){ _b.add(k); });
  }
  if (typeof EventTarget === 'function' && EventTarget.prototype) {
    Object.getOwnPropertyNames(EventTarget.prototype).forEach(function(k){ _b.add(k); });
  }
  ['undefined','NaN','Infinity','eval','window','self','globalThis'].forEach(function(k){ _b.add(k); });
  globalThis.__diting_builtins = _b;
} catch (e) {}
var _emit = console.debug.bind(console);
var _pfx = "\u0000__diting_cdp_ev__:";
var _send = function(m, p) { _emit(_pfx + JSON.stringify({ method: m, params: p })); };
var _seq = 0;
var _popups = Object.create(null);
var _namedPopups = Object.create(null);
globalThis.__diting_popups = _popups;
function _resolve(u) {
  if (u === undefined || u === null || u === '' || u === 'about:blank') return 'about:blank';
  try { return new URL(String(u), location.href).href; } catch (e) { return String(u); }
}
window.open = function open(url, target, features) {
  var tgt = (target === undefined || target === null) ? '' : String(target);
  var resolved = _resolve(url);
  if (tgt === '_self') {
    _send('__diting_self_nav', { url: resolved });
    return window;
  }
  if (tgt && tgt !== '_blank' && tgt !== '_parent' && tgt !== '_top') {
    var existing = _namedPopups[tgt];
    if (existing && !existing.closed) {
      existing.location.href = resolved;
      return existing;
    }
  }
  var pid = 'popup_' + (++_seq);
  var curUrl = resolved;
  var handle = {
    closed: false,
    opener: window,
    name: (tgt && tgt !== '_blank') ? tgt : '',
    location: {
      get href() { return curUrl; },
      set href(v) {
        curUrl = _resolve(v);
        _send('__diting_popup_nav', { popupId: pid, url: curUrl });
      },
      assign: function(v) { handle.location.href = v; },
      replace: function(v) { handle.location.href = v; },
      toString: function() { return curUrl; }
    },
    close: function() {
      if (!handle.closed) {
        handle.closed = true;
        if (handle.name && _namedPopups[handle.name] === handle) {
          delete _namedPopups[handle.name];
        }
        _send('__diting_popup_close', { popupId: pid });
      }
    },
    focus: function() {},
    blur: function() {},
    postMessage: function(msg, targetOrigin) {
      _send('__diting_popup_postmsg', { popupId: pid, msg: msg, origin: location.origin });
    }
  };
  var feat = (features === undefined || features === null) ? '' : String(features).toLowerCase();
  var noopener = /(?:^|[,\s])(?:noopener|noreferrer)(?:$|[,\s=])/.test(feat);
  _popups[pid] = handle;
  if (handle.name) _namedPopups[handle.name] = handle;
  _send('__diting_window_open', { popupId: pid, url: resolved, target: tgt, noopener: noopener, background: false });
  return noopener ? null : handle;
};
if (typeof window.addEventListener === 'function') {
  window.addEventListener('click', function(ev) {
    if (!ev || ev.defaultPrevented) return;
    var el = ev.target;
    while (el && el.nodeType === 1) {
      var tag = el.tagName && el.tagName.toUpperCase();
      if (tag === 'A' || tag === 'AREA') {
        var href = el.getAttribute && el.getAttribute('href');
        var tgt = (el.getAttribute && el.getAttribute('target')) || '';
        if (href && tgt && tgt !== '_self' && tgt !== '_parent' && tgt !== '_top') {
          ev.preventDefault();
          var rel = String((el.getAttribute && el.getAttribute('rel')) || '').toLowerCase().split(/\s+/);
          var implicitNoopener = tgt.toLowerCase() === '_blank' && rel.indexOf('opener') === -1;
          var explicitNoopener = rel.indexOf('noopener') !== -1 || rel.indexOf('noreferrer') !== -1;
          window.open(href, tgt, (implicitNoopener || explicitNoopener) ? 'noopener' : '');
        }
        break;
      }
      el = el.parentNode;
    }
  });
  window.addEventListener('auxclick', function(ev) {
    if (!ev || ev.defaultPrevented || ev.button !== 1) return;
    var el = ev.target;
    while (el && el.nodeType === 1) {
      var tag = el.tagName && el.tagName.toUpperCase();
      if (tag === 'A' || tag === 'AREA') {
        var href = el.getAttribute && el.getAttribute('href');
        if (href) {
          ev.preventDefault();
          var pid = 'popup_' + (++_seq);
          _send('__diting_window_open', { popupId: pid, url: _resolve(href), target: '_blank', noopener: true, background: true });
        }
        break;
      }
      el = el.parentNode;
    }
  });
}
window.close = function close() {
  _send('__diting_window_close', {});
};
if (typeof XMLHttpRequest === 'function' && XMLHttpRequest.prototype) {
  var _origOpen = XMLHttpRequest.prototype.open;
  var _origSend = XMLHttpRequest.prototype.send;
  if (typeof _origOpen === 'function' && typeof _origSend === 'function') {
    XMLHttpRequest.prototype.open = function(method, url) {
      this.__diting_xhr_m = String(method || 'GET').toUpperCase();
      this.__diting_xhr_u = _resolve(url);
      this.__diting_xhr_async = (arguments.length < 3) ? true : Boolean(arguments[2]);
      return _origOpen.apply(this, arguments);
    };
    XMLHttpRequest.prototype.send = function() {
      var u = this.__diting_xhr_u;
      if (u) {
        _send('__diting_xhr_hint', { url: u, method: this.__diting_xhr_m || 'GET' });
      }
      try {
        return _origSend.apply(this, arguments);
      } catch (e) {
        if (!this.__diting_xhr_async && u && e && e.name === 'NetworkError' && e.message === 'A network error occurred.') {
          throw new DOMException("Failed to execute 'send' on 'XMLHttpRequest': Failed to load '" + u + "'.", 'NetworkError');
        }
        throw e;
      }
    };
  }
}
if (typeof EventSource === 'function') {
  var _OrigES = EventSource;
  var _WrappedES = function EventSource(url, init) {
    if (!globalThis.__diting_fetch_enabled) {
      return new _OrigES(url, init);
    }
    var self = Object.create(_OrigES.prototype);
    var resolved = _resolve(url);
    var withCreds = Boolean(init && init.withCredentials);
    var state = 0;
    var closed = false;
    var listeners = Object.create(null);
    var fire = function(ev) {
      var prop = self['on' + ev.type];
      if (typeof prop === 'function') { try { prop.call(self, ev); } catch (_) {} }
      var arr = listeners[ev.type];
      if (arr) {
        arr.slice().forEach(function(fn) {
          try { if (typeof fn === 'function') fn.call(self, ev); else if (fn && typeof fn.handleEvent === 'function') fn.handleEvent(ev); } catch (_) {}
        });
      }
    };
    Object.defineProperties(self, {
      url: { get: function() { return resolved; }, enumerable: true },
      withCredentials: { get: function() { return withCreds; }, enumerable: true },
      readyState: { get: function() { return state; }, enumerable: true },
      CONNECTING: { value: 0 }, OPEN: { value: 1 }, CLOSED: { value: 2 }
    });
    self.onopen = null; self.onmessage = null; self.onerror = null;
    self.addEventListener = function(t, fn) { (listeners[t] || (listeners[t] = [])).push(fn); };
    self.removeEventListener = function(t, fn) { if (listeners[t]) listeners[t] = listeners[t].filter(function(f){ return f !== fn; }); };
    self.dispatchEvent = function(ev) { fire(ev); return true; };
    self.close = function() { closed = true; state = 2; };
    fetch(resolved, { method: 'GET', headers: { 'Accept': 'text/event-stream', 'Cache-Control': 'no-cache' }, credentials: withCreds ? 'include' : 'same-origin' })
      .then(function(resp) {
        if (closed) return;
        var ct = (resp.headers && resp.headers.get('content-type')) || '';
        if (!resp.ok || ct.toLowerCase().indexOf('text/event-stream') === -1) {
          state = 2; fire(new Event('error')); return;
        }
        state = 1; fire(new Event('open'));
        return resp.text().then(function(txt) {
          if (closed) return;
          var blocks = txt.replace(/\r\n/g, '\n').replace(/\r/g, '\n').split('\n\n');
          for (var i = 0; i < blocks.length; i++) {
            if (closed) break;
            var lines = blocks[i].split('\n');
            var evType = 'message', dataLines = [], lastId = '';
            for (var j = 0; j < lines.length; j++) {
              var ln = lines[j];
              if (!ln || ln[0] === ':') continue;
              var col = ln.indexOf(':');
              var field = col === -1 ? ln : ln.slice(0, col);
              var val = col === -1 ? '' : ln.slice(col + 1);
              if (val[0] === ' ') val = val.slice(1);
              if (field === 'event') evType = val;
              else if (field === 'data') dataLines.push(val);
              else if (field === 'id') lastId = val;
            }
            if (dataLines.length) {
              var origin = '';
              try { origin = new URL(resolved).origin; } catch (_) {}
              fire(new MessageEvent(evType, { data: dataLines.join('\n'), origin: origin, lastEventId: lastId }));
            }
          }
        });
      })
      .catch(function() { if (!closed) { state = 2; fire(new Event('error')); } });
    return self;
  };
  _WrappedES.prototype = _OrigES.prototype;
  _WrappedES.CONNECTING = 0; _WrappedES.OPEN = 1; _WrappedES.CLOSED = 2;
  globalThis.EventSource = _WrappedES;
}
})();"#;

pub(super) fn hook_js() -> String {
    format!("{POPUP_HOOK_JS}\n{}", include_str!("media_hook.js"))
}

/// Handle internal `__diting_*` popup/self-nav/self-close signals emitted by
/// `POPUP_HOOK_JS`. Returns `true` when consumed so they never leak to CDP clients.
pub(super) fn maybe_handle(hub: &mut Hub, target_id: &str, method: &str, params: &Value) -> bool {
    let Some(shared) = hub.self_ref.as_ref().and_then(|w| w.upgrade()) else {
        return false;
    };
    let tid = target_id.to_string();
    match method {
        "__diting_media_load" => {
            super::media_load::spawn_media_load(shared, tid, params.clone());
            true
        }
        "__diting_worker_created" => {
            super::workers::on_worker_created(hub, target_id, params);
            true
        }
        "__diting_worker_destroyed" => {
            super::workers::on_worker_destroyed(hub, target_id, params);
            true
        }
        "__diting_worker_req" => {
            super::workers::on_worker_request_will_be_sent(hub, target_id, params);
            true
        }
        "__diting_self_nav" => {
            let url = params
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("about:blank")
                .to_string();
            tokio::spawn(async move {
                // Let the originating Runtime.evaluate / Runtime.callFunctionOn
                // reply flush onto the WebSocket before realm teardown begins.
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                super::navigation::navigate_target_bg(shared, tid, url).await;
            });
            true
        }
        "__diting_window_open" => {
            let popup_id = params
                .get("popupId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let url = params
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("about:blank")
                .to_string();
            let noopener = params
                .get("noopener")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let background = params
                .get("background")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            tokio::spawn(async move {
                open_popup_target(shared, tid, popup_id, url, noopener, background).await;
            });
            true
        }
        "__diting_popup_nav" => {
            let popup_id = params
                .get("popupId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let url = params
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("about:blank")
                .to_string();
            tokio::spawn(async move {
                navigate_popup_target(shared, tid, popup_id, url).await;
            });
            true
        }
        "__diting_popup_close" => {
            let popup_id = params
                .get("popupId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            tokio::spawn(async move {
                close_popup_target(shared, tid, popup_id).await;
            });
            true
        }
        "__diting_window_close" => {
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                let _ = super::target::close_http_target(shared, &tid).await;
            });
            true
        }
        "__diting_xhr_hint" => {
            if let (Some(url), Some(m)) = (
                params.get("url").and_then(Value::as_str),
                params.get("method").and_then(Value::as_str),
            ) {
                if let Some(page) = hub.pages.get(target_id) {
                    if let Ok(mut q) = page.pending_xhr_hints.lock() {
                        if q.len() >= 128 {
                            q.pop_front();
                        }
                        q.push_back((url.to_string(), m.to_ascii_uppercase()));
                    }
                }
            }
            true
        }
        "__diting_popup_postmsg" => true,
        _ => false,
    }
}

async fn open_popup_target(
    hub: SharedHub,
    opener_target_id: String,
    popup_id: String,
    url: String,
    noopener: bool,
    background: bool,
) {
    let Some((owner, context, base_ctx, context_jar)) = ({
        let mut guard = hub.lock().await;
        let info = guard
            .pages
            .get(&opener_target_id)
            .map(|p| (p.owner, p.context.clone()));
        info.map(|(owner, ctx)| {
            let b = guard.next_page_ctx_base + 1;
            guard.next_page_ctx_base += 1000;
            let jar = guard.context_jars.get(&ctx).cloned();
            (owner, ctx, b, jar)
        })
    }) else {
        return;
    };

    let engine = {
        let mut mgr = SESSIONS.lock().await;
        mgr.evict_expired();
        mgr.create_with_cookie_jar(Some("about:blank"), context_jar)
    };
    if send_command(&engine, |reply| SessionCommand::InitialNavigation { reply })
        .await
        .is_err()
    {
        crate::session::close_session_and_wait(&engine).await;
        return;
    }
    let _ = send_command(&engine, |reply| SessionCommand::Page {
        op: crate::session::PageOp::StoragePartition {
            partition: Some(format!("cdp:{owner}:{context}")),
        },
        reply,
    })
    .await;
    let _ = send_command(&engine, |reply| SessionCommand::Page {
        op: crate::session::PageOp::AddInitScript {
            identifier: "__diting_ti_natives".to_string(),
            source: super::text_input::TEXT_INPUT_NATIVES_JS.to_string(),
            run_immediately: true,
        },
        reply,
    })
    .await;
    let _ = send_command(&engine, |reply| SessionCommand::Page {
        op: crate::session::PageOp::AddInitScript {
            identifier: "__diting_popup_hook".to_string(),
            source: hook_js(),
            run_immediately: true,
        },
        reply,
    })
    .await;

    let want_nav = !url.is_empty() && url != "about:blank";
    let child_target_id = new_id();
    let page = PageSlot {
        owner,
        target_id: child_target_id.clone(),
        engine_session: engine.clone(),
        context,
        url: "about:blank".to_string(),
        unreachable_url: None,
        opener_id: Some(opener_target_id.clone()),
        opener_frame_id: Some(opener_target_id.clone()),
        can_access_opener: !noopener,
        pending_popup_url: None,
        title: String::new(),
        loader: 1,
        announced: std::collections::HashSet::new(),
        announced_order: std::collections::VecDeque::new(),
        doc_rows: std::collections::HashMap::new(),
        fetch: None,
        dialog: None,
        extra_headers: std::collections::HashMap::new(),
        next_ctx: base_ctx + 1,
        dom_next: 1,
        worlds: vec![World {
            id: base_ctx,
            name: None,
            frame_id: None,
        }],
        child_frames: Vec::new(),
        bindings: std::collections::HashMap::new(),
        init_scripts: Vec::new(),
        init_worlds: Vec::new(),
        history_id_base: super::hub::alloc_history_id_base(),
        compiled_scripts: std::collections::HashMap::new(),
        object_groups: std::collections::HashMap::new(),
        object_frames: std::collections::HashMap::new(),
        dom_front_pushed: false,
        io_streams: std::sync::Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
        ignore_input_events: false,
        intercept_file_chooser: false,
        v8_inspector: None,
        dom_breakpoints: std::collections::HashSet::new(),
        event_breakpoints: std::collections::HashSet::new(),
        xhr_breakpoints: std::collections::HashSet::new(),
        main_csp: None,
        csp_issue_emitted: false,
        geolocation_script_id: None,
        file_chooser_script_id: None,
        touch_active: false,
        pending_xhr_hints: std::sync::Mutex::new(std::collections::VecDeque::new()),
        push_tx: None,
        mime_type: "text/html".to_string(),
        deferred_load_loader: None,
        pause_kind: std::sync::Arc::new(std::sync::Mutex::new(None)),
        paused_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        resumed_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        log_entries: std::sync::Mutex::new(Vec::new()),
    };
    let mut page = page;
    page.push_tx = super::push::follow(hub.clone(), child_target_id.clone(), &engine).await;

    let mut out = Out::default();
    let defer_for_debugger;
    let mut prev_active_engine: Option<String> = None;
    {
        let mut guard = hub.lock().await;
        let (_, auto_attach, waiting) = guard.flags(owner);
        defer_for_debugger = want_nav && auto_attach && waiting;
        if defer_for_debugger {
            page.pending_popup_url = Some(url.clone());
        }
        let info = info_of(&guard, &page);
        guard.pages.insert(child_target_id.clone(), page);
        if !background {
            if let Some(prev_id) = guard.active_target.replace(child_target_id.clone()) {
                guard.activation_order.retain(|id| id != &child_target_id);
                guard.activation_order.push(child_target_id.clone());
                if prev_id != child_target_id {
                    prev_active_engine =
                        guard.pages.get(&prev_id).map(|p| p.engine_session.clone());
                    let sc: Vec<(u64, Option<String>)> = guard
                        .sessions
                        .values()
                        .filter(|s| s.on(&prev_id) && s.screencast_on)
                        .map(|s| (s.client, guard.level(Some(s.id.as_str()))))
                        .collect();
                    for to in sc {
                        super::deliver(
                            &guard,
                            &mut out,
                            0,
                            to,
                            "Page.screencastVisibilityChanged",
                            json!({ "visible": false }),
                        );
                    }
                }
            }
        }
        if !popup_id.is_empty() {
            guard.popup_targets.insert(
                (opener_target_id.clone(), popup_id),
                child_target_id.clone(),
            );
        }
        let watchers: Vec<u64> = guard
            .clients
            .iter()
            .filter(|(_, s)| s.discover)
            .map(|(cid, _)| *cid)
            .collect();
        for watcher in watchers {
            super::deliver(
                &guard,
                &mut out,
                0,
                (watcher, None),
                "Target.targetCreated",
                json!({ "targetInfo": info }),
            );
        }
        if auto_attach {
            let _ =
                guard.attach_page_from(&child_target_id, 0, owner, None, true, waiting, &mut out);
        }
    }
    for (outbox, frame) in out.spill {
        let _ = outbox.send(frame);
    }
    if background {
        super::inspector_extra::set_page_visibility(&engine, false).await;
    } else if let Some(prev_eng) = prev_active_engine {
        super::inspector_extra::set_page_visibility(&prev_eng, false).await;
    }
    super::trace::maybe_start_page_profiler(&hub, &child_target_id).await;
    if want_nav && !defer_for_debugger {
        super::navigation::navigate_target_bg(hub, child_target_id, url).await;
        if background {
            super::inspector_extra::set_page_visibility(&engine, false).await;
        }
    }
}

async fn wait_popup_target(hub: &SharedHub, opener_id: &str, popup_id: &str) -> Option<String> {
    for _ in 0..200 {
        if let Some(tid) = hub
            .lock()
            .await
            .popup_targets
            .get(&(opener_id.to_string(), popup_id.to_string()))
            .cloned()
        {
            return Some(tid);
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    None
}

async fn navigate_popup_target(
    hub: SharedHub,
    opener_target_id: String,
    popup_id: String,
    url: String,
) {
    if let Some(child_tid) = wait_popup_target(&hub, &opener_target_id, &popup_id).await {
        super::navigation::navigate_target_bg(hub, child_tid, url).await;
    }
}

async fn close_popup_target(hub: SharedHub, opener_target_id: String, popup_id: String) {
    if let Some(child_tid) = wait_popup_target(&hub, &opener_target_id, &popup_id).await {
        let _ = super::target::close_http_target(hub, &child_tid).await;
    }
}

/// Touch `CDP_EVENT_PREFIX` so the prefix stays synced with `POPUP_HOOK_JS`.
#[allow(dead_code)]
const _: &str = CDP_EVENT_PREFIX;
