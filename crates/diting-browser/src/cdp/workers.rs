//! CDP DedicatedWorker (`type: "worker"`) and SharedWorker (`type: "shared_worker"`)
//! targets, auto-attached to page sessions that ran `Target.setAutoAttach`.

use serde_json::{json, Value};

use super::params::{invalid, optional_boolean, optional_string, string};
use super::{ack, deliver, new_id, ok, Attached, Failure, Hub, Out, SessionSlot, SharedHub};
use crate::session::{send_command, SessionCommand};

/// DedicatedWorker & SharedWorker CDP target lifecycle bridge injected into
/// CDP-owned pages (WebIDL-preserving).
pub(super) const WORKER_TARGET_HOOK_JS: &str = r#"(function(){
var _send = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.mintEventJsonEmitter === 'function')
  ? globalThis.__diting_cdp.mintEventJsonEmitter()
  : function() {};
if (typeof Worker === 'function' && !globalThis.__diting_worker_hooked) {
  globalThis.__diting_worker_hooked = true;
  var _workerSeq = 0;
  var _workers = Object.create(null);
  function _wrapWorkerCtor(ctorName, idPrefix, shared) {
    var Orig = globalThis[ctorName];
    if (typeof Orig !== 'function') return null;
    var desc = Object.getOwnPropertyDescriptor(globalThis, ctorName);
    var Wrapped = ({ [ctorName]: function(scriptURL) {
      if (!new.target) return Orig.apply(this, arguments);
      var w = Reflect.construct(Orig, arguments, new.target);
      var wid = (w && w.__diting_wid) ? String(w.__diting_wid) : (idPrefix + (++_workerSeq));
      var resolved = (w && typeof w._url === 'string' && w._url) ? w._url : '';
      var wname = (w && typeof w._name === 'string') ? w._name : '';
      _workers[wid] = w;
      if (w && !w.__diting_wid) {
        try {
          Object.defineProperty(w, '__diting_wid', {
            value: wid, writable: false, enumerable: false, configurable: true
          });
        } catch (e) {}
      }
      _send('__diting_worker_created', { wid: wid, url: resolved, name: wname, shared: shared });
      return w;
    } })[ctorName];
    Object.defineProperty(Wrapped, 'prototype', {
      value: Orig.prototype, writable: false, enumerable: false, configurable: false
    });
    try { Object.setPrototypeOf(Wrapped, Object.getPrototypeOf(Orig)); } catch (e) {}
    try {
      Object.defineProperty(Orig.prototype, 'constructor', {
        value: Wrapped, writable: true, enumerable: false, configurable: true
      });
    } catch (e) {}
    Object.defineProperty(globalThis, ctorName, {
      value: Wrapped,
      writable: desc ? !!desc.writable : true,
      enumerable: desc ? !!desc.enumerable : false,
      configurable: desc ? !!desc.configurable : true
    });
    return Orig;
  }
  var _OrigWorker = _wrapWorkerCtor('Worker', 'w_', false);
  var _origTerminate = _OrigWorker && _OrigWorker.prototype && _OrigWorker.prototype.terminate;
  if (typeof _origTerminate === 'function') {
    var _wrappedTerminate = ({
      terminate: function() {
        var wid = this && this.__diting_wid;
        var ret = _origTerminate.apply(this, arguments);
        if (wid && _workers[wid]) {
          delete _workers[wid];
          _send('__diting_worker_destroyed', { wid: wid });
        }
        return ret;
      }
    }).terminate;
    Object.defineProperty(_OrigWorker.prototype, 'terminate', {
      value: _wrappedTerminate,
      writable: true,
      enumerable: true,
      configurable: true
    });
  }
  if (!globalThis.__diting_shared_worker_hooked) {
    globalThis.__diting_shared_worker_hooked = true;
    _wrapWorkerCtor('SharedWorker', 'sw_', true);
  }

  globalThis.__diting_worker_eval = function(wid, expr, isCall, args, awaitPromise) {
    var w = _workers[wid];
    if (!w) return { ok: false, error: 'Worker terminated', logs: [] };
    var ws = w._workerSelf || (w._inst && w._inst.scope);
    if (!ws) {
      var u;
      try { u = new URL(w._url || '', location.href); } catch (e) { u = location; }
      ws = {
        name: w._name || '',
        location: {
          href: u.href,
          origin: u.origin,
          protocol: u.protocol,
          host: u.host,
          hostname: u.hostname,
          port: u.port,
          pathname: u.pathname,
          search: u.search,
          hash: u.hash
        }
      };
      ws.self = ws;
      ws.globalThis = ws;
      w._workerSelf = ws;
    }
    var logs = [];
    var wConsole = {
      log: function() { logs.push({ type: 'log', args: Array.prototype.slice.call(arguments) }); },
      info: function() { logs.push({ type: 'info', args: Array.prototype.slice.call(arguments) }); },
      warn: function() { logs.push({ type: 'warning', args: Array.prototype.slice.call(arguments) }); },
      error: function() { logs.push({ type: 'error', args: Array.prototype.slice.call(arguments) }); },
      debug: function() { logs.push({ type: 'debug', args: Array.prototype.slice.call(arguments) }); }
    };
    var pack = function(val) {
      if (val === undefined) return { ok: true, isUndefined: true, logs: logs };
      return { ok: true, isUndefined: false, value: val, logs: logs };
    };
    try {
      var body = isCall
        ? 'with (self) { return (function(console, document, window, self, globalThis) { return (' + expr + ').apply(self, __args); })(__wConsole, undefined, undefined, self, self); }'
        : 'with (self) { return (function(console, document, window, self, globalThis) { return (' + expr + '); })(__wConsole, undefined, undefined, self, self); }';
      var runner = new Function('self', '__wConsole', 'name', 'location', '__args', body);
      var res = runner(ws, wConsole, ws.name !== undefined ? ws.name : (w._name || ''), ws.location, args || []);
      if (awaitPromise && res && typeof res.then === 'function') {
        return res.then(pack, function(err) {
          return { ok: false, error: err && err.message ? String(err.message) : String(err), logs: logs };
        });
      }
      return pack(res);
    } catch (err) {
      return { ok: false, error: err && err.message ? String(err.message) : String(err), logs: logs };
    }
  };
}
})();"#;

#[derive(Clone)]
pub(super) struct WorkerSlot {
    pub(super) target_id: String,
    pub(super) parent_target: String,
    pub(super) wid: String,
    pub(super) url: String,
    pub(super) name: String,
    pub(super) context: String,
    pub(super) world_id: i64,
    pub(super) is_shared: bool,
    pub(super) clients: std::collections::HashSet<String>,
    pub(super) client_wids: std::collections::HashMap<String, String>,
}

pub(super) fn worker_info(w: &WorkerSlot, attached: bool) -> Value {
    json!({
        "targetId": w.target_id,
        "type": if w.is_shared { "shared_worker" } else { "worker" },
        "title": w.url,
        "url": w.url,
        "attached": attached,
        "canAccessOpener": false,
        "browserContextId": w.context,
    })
}

/// Find every worker session with `Network.enable` active that owns requests
/// tagged with `(parent_target, wid)`.
pub(super) fn worker_network_sessions(
    hub: &Hub,
    parent_target: &str,
    wid: &str,
) -> Vec<(u64, Option<String>)> {
    let matching_tids: Vec<&str> = hub
        .workers
        .values()
        .filter(|w| {
            (w.parent_target == parent_target && w.wid == wid)
                || w.client_wids.get(parent_target).is_some_and(|cw| cw == wid)
        })
        .map(|w| w.target_id.as_str())
        .collect();
    if matching_tids.is_empty() {
        return Vec::new();
    }
    hub.sessions
        .values()
        .filter(|slot| {
            slot.network_on
                && matches!(&slot.attached, Attached::Worker(tid) if matching_tids.contains(&tid.as_str()))
        })
        .map(|slot| (slot.client, hub.level(Some(&slot.id))))
        .collect()
}

/// Explicitly attach a worker/shared_worker target via `Target.attachToTarget`.
pub(super) fn attach_worker_explicit(
    hub: &mut Hub,
    worker_tid: &str,
    client: u64,
    parent: Option<&str>,
    flat: bool,
    out: &mut Out,
) -> Result<String, Failure> {
    let Some(worker) = hub.workers.get(worker_tid).cloned() else {
        return Err(invalid("No target with given id found"));
    };
    let mut slot = SessionSlot::new(
        client,
        Attached::Worker(worker_tid.to_string()),
        parent,
        false,
        false,
    );
    slot.flat = flat;
    let sid = slot.id.clone();
    hub.sessions.insert(sid.clone(), slot);
    let parent_level = hub.level(parent);
    deliver(
        hub,
        out,
        client,
        (client, parent_level),
        "Target.attachedToTarget",
        json!({
            "sessionId": sid,
            "targetInfo": worker_info(&worker, true),
            "waitingForDebugger": false,
        }),
    );
    Ok(sid)
}

/// Auto-attach a `shared_worker` target to a browser client or browser session.
#[allow(clippy::too_many_arguments)]
pub(super) fn attach_shared_worker(
    hub: &mut Hub,
    worker_tid: &str,
    client: u64,
    parent: Option<&str>,
    auto: bool,
    waiting: bool,
    flat: bool,
    out: &mut Out,
) {
    let Some(worker) = hub.workers.get(worker_tid).cloned() else {
        return;
    };
    let already = hub.sessions.values().any(|s| {
        s.client == client
            && s.parent.as_deref() == parent
            && s.auto == auto
            && matches!(&s.attached, Attached::Worker(id) if id == worker_tid)
    });
    if already {
        return;
    }
    let mut slot = SessionSlot::new(
        client,
        Attached::Worker(worker_tid.to_string()),
        parent,
        auto,
        false,
    );
    slot.flat = flat;
    slot.waiting_for_debugger = waiting;
    let sid = slot.id.clone();
    hub.sessions.insert(sid.clone(), slot);
    let parent_level = hub.level(parent);
    deliver(
        hub,
        out,
        0,
        (client, parent_level),
        "Target.attachedToTarget",
        json!({
            "sessionId": sid,
            "targetInfo": worker_info(&worker, true),
            "waitingForDebugger": waiting,
        }),
    );
}

fn origin_of(url: &str) -> String {
    super::url_origin(url).unwrap_or_default()
}

use super::now_secs;

/// Attach `worker_tid` to a single parent page session, emitting
/// `Target.attachedToTarget` on that parent session's level.
pub(super) fn attach_worker_to_session(
    hub: &mut Hub,
    worker_tid: &str,
    parent_sid: &str,
    local: u64,
    out: &mut Out,
) {
    let Some(worker) = hub.workers.get(worker_tid).cloned() else {
        return;
    };
    let Some(parent) = hub.sessions.get(parent_sid).cloned() else {
        return;
    };
    // Avoid attaching the same worker twice on the same parent session.
    let already = hub.sessions.values().any(|s| {
        s.parent.as_deref() == Some(parent_sid)
            && matches!(&s.attached, Attached::Worker(id) if id == worker_tid)
    });
    if already {
        return;
    }
    let mut slot = SessionSlot::new(
        parent.client,
        Attached::Worker(worker_tid.to_string()),
        Some(parent_sid),
        true,
        false,
    );
    slot.flat = parent.page_auto_attach_flatten;
    slot.waiting_for_debugger = parent.page_auto_attach_wait;
    let sid = slot.id.clone();
    hub.sessions.insert(sid.clone(), slot);
    let parent_level = hub.level(Some(parent_sid));
    deliver(
        hub,
        out,
        local,
        (parent.client, parent_level),
        "Target.attachedToTarget",
        json!({
            "sessionId": sid,
            "targetInfo": worker_info(&worker, true),
            "waitingForDebugger": parent.page_auto_attach_wait,
        }),
    );
}

/// Handle `__diting_worker_created` from `media_hook.js`.
fn worker_url_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let u = url::Url::parse(trimmed).ok()?;
    if u.scheme() == "blob" {
        let inner = url::Url::parse(u.path()).ok()?;
        if matches!(inner.scheme(), "http" | "https") {
            return Some(inner.origin().ascii_serialization());
        }
        return None;
    }
    if matches!(u.scheme(), "http" | "https") {
        return Some(u.origin().ascii_serialization());
    }
    None
}

pub(super) fn on_worker_created(hub: &mut Hub, parent_target: &str, params: &Value) {
    let wid = params
        .get("wid")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let url = params
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let is_shared = params
        .get("shared")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if wid.is_empty() || url.is_empty() {
        return;
    }
    let Some((context, parent_url)) = hub
        .pages
        .get(parent_target)
        .map(|p| (p.context.clone(), p.url.clone()))
    else {
        return;
    };
    const MAX_WORKERS_PER_PAGE: usize = 64;
    if hub
        .workers
        .values()
        .filter(|w| w.parent_target == parent_target || w.clients.contains(parent_target))
        .count()
        >= MAX_WORKERS_PER_PAGE
    {
        return;
    }
    if is_shared {
        // Deduplicate SharedWorker targets per (context, origin, url, name) so
        // only same-origin pages can attach to an existing SharedWorker target
        // (opaque/cross-origin pages never join another origin's SharedWorker).
        let worker_origin = worker_url_origin(&url);
        let parent_origin = worker_url_origin(&parent_url);
        let same_origin_ok = worker_origin.is_some() && worker_origin == parent_origin;
        if same_origin_ok {
            let pages = &hub.pages;
            if let Some(existing) = hub.workers.values_mut().find(|w| {
                w.is_shared
                    && w.context == context
                    && w.url == url
                    && w.name == name
                    && pages
                        .get(&w.parent_target)
                        .and_then(|ep| worker_url_origin(&ep.url))
                        == worker_origin
            }) {
                existing.clients.insert(parent_target.to_string());
                existing.client_wids.insert(parent_target.to_string(), wid);
                return;
            }
        }
    }
    let worker_tid = new_id().to_uppercase();
    let mut clients = std::collections::HashSet::new();
    clients.insert(parent_target.to_string());
    let mut client_wids = std::collections::HashMap::new();
    client_wids.insert(parent_target.to_string(), wid.clone());
    let slot = WorkerSlot {
        target_id: worker_tid.clone(),
        parent_target: parent_target.to_string(),
        wid,
        url,
        name,
        context,
        world_id: 1,
        is_shared,
        clients,
        client_wids,
    };
    hub.workers.insert(worker_tid.clone(), slot.clone());

    let mut out = Out::default();
    let discoverers: Vec<u64> = hub
        .clients
        .iter()
        .filter(|(_, c)| c.discover)
        .map(|(&cid, _)| cid)
        .collect();
    for cid in discoverers {
        deliver(
            hub,
            &mut out,
            0,
            (cid, None),
            "Target.targetCreated",
            json!({ "targetInfo": worker_info(&slot, false) }),
        );
    }

    if is_shared {
        let root_watchers: Vec<(u64, bool)> = hub
            .clients
            .iter()
            .filter(|(_, c)| c.auto_attach_shared_worker)
            .map(|(&cid, c)| (cid, c.auto_attach_shared_worker_wait))
            .collect();
        for (cid, wait) in root_watchers {
            attach_shared_worker(hub, &worker_tid, cid, None, true, wait, true, &mut out);
        }
        let session_watchers: Vec<(u64, String, bool)> = hub
            .sessions
            .values()
            .filter(|s| s.auto_attach_shared_worker)
            .map(|s| (s.client, s.id.clone(), s.auto_attach_shared_worker_wait))
            .collect();
        for (cid, sid, wait) in session_watchers {
            attach_shared_worker(
                hub,
                &worker_tid,
                cid,
                Some(&sid),
                true,
                wait,
                true,
                &mut out,
            );
        }
    } else {
        let parent_sids: Vec<String> = hub
            .sessions
            .values()
            .filter(|s| {
                matches!(&s.attached, Attached::Page(tid) if tid == parent_target)
                    && s.page_auto_attach
                    && s.page_auto_attach_worker
            })
            .map(|s| s.id.clone())
            .collect();
        for psid in parent_sids {
            attach_worker_to_session(hub, &worker_tid, &psid, 0, &mut out);
        }
    }

    super::hub::drain_spill(out.spill);
}

/// Handle `__diting_worker_req`: emit an early `Network.requestWillBeSent` on
/// any worker session with `Network.enable` active so in-flight worker requests
/// (even when `Fetch.enable` is not armed) appear immediately on the worker target.
pub(super) fn on_worker_request_will_be_sent(hub: &mut Hub, parent_target: &str, params: &Value) {
    let wid = params.get("wid").and_then(Value::as_str).unwrap_or("");
    let request_id = params
        .get("requestId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let url = params.get("url").and_then(Value::as_str).unwrap_or("");
    let method = params
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET");
    let resource_type = params
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("Fetch");
    if wid.is_empty() || request_id.is_empty() || url.is_empty() {
        return;
    }
    let sessions = worker_network_sessions(hub, parent_target, wid);
    if sessions.is_empty() {
        return;
    }
    let doc_url = {
        let Some(page) = hub.pages.get_mut(parent_target) else {
            return;
        };
        if !page.announced.insert(request_id.to_string()) {
            return;
        }
        page.announced_order.push_back(request_id.to_string());
        while page.announced_order.len() > 1024 {
            if let Some(oldest) = page.announced_order.pop_front() {
                page.announced.remove(&oldest);
            }
        }
        page.url.clone()
    };
    let now = now_secs();
    let frame = json!({
        "requestId": request_id,
        "loaderId": "",
        "documentURL": doc_url,
        "request": {
            "url": url,
            "method": method,
            "headers": {},
            "initialPriority": "High",
            "referrerPolicy": "strict-origin-when-cross-origin",
            "mixedContentType": "none",
        },
        "timestamp": now,
        "wallTime": now,
        "initiator": { "type": "script", "stack": { "callFrames": [] } },
        "redirectHasExtraInfo": false,
        "type": resource_type,
        "hasUserGesture": false,
    });
    let mut out = Out::default();
    for (cid, level) in sessions {
        deliver(
            hub,
            &mut out,
            0,
            (cid, level),
            "Network.requestWillBeSent",
            frame.clone(),
        );
    }
    super::hub::drain_spill(out.spill);
}

/// Handle `__diting_worker_console`: emit `Runtime.consoleAPICalled` strictly
/// on `Attached::Worker` CDP sessions with `Runtime.enable` active so Dedicated
/// Worker console output never leaks onto the parent Page session.
pub(super) fn on_worker_console(hub: &mut Hub, parent_target: &str, params: &Value) {
    let wid = params.get("wid").and_then(Value::as_str).unwrap_or("");
    let level = params.get("level").and_then(Value::as_str).unwrap_or("log");
    let text = params.get("text").and_then(Value::as_str).unwrap_or("");
    if wid.is_empty() {
        return;
    }
    let Some(kind) = super::runtime::console_type(level) else {
        return;
    };
    let matching: Vec<(String, i64)> = hub
        .workers
        .values()
        .filter(|w| {
            (w.parent_target == parent_target && w.wid == wid)
                || w.client_wids.get(parent_target).is_some_and(|cw| cw == wid)
        })
        .map(|w| (w.target_id.clone(), w.world_id))
        .collect();
    if matching.is_empty() {
        return;
    }
    let ts = now_secs() * 1000.0;
    let mut out = Out::default();
    for (wtid, world_id) in matching {
        let listeners: Vec<(u64, Option<String>)> = hub
            .sessions
            .values()
            .filter(|s| {
                s.runtime_on && matches!(&s.attached, Attached::Worker(tid) if tid == &wtid)
            })
            .map(|s| (s.client, hub.level(Some(&s.id))))
            .collect();
        if listeners.is_empty() {
            continue;
        }
        let ev = json!({
            "type": kind,
            "args": [{ "type": "string", "value": text }],
            "executionContextId": world_id,
            "timestamp": ts,
        });
        for (cid, lvl) in listeners {
            deliver(
                hub,
                &mut out,
                0,
                (cid, lvl),
                "Runtime.consoleAPICalled",
                ev.clone(),
            );
        }
    }
    super::hub::drain_spill(out.spill);
}

/// Auto-attach every live `shared_worker` target to `client`/`session`.
pub(super) fn attach_existing_shared_workers(
    hub: &mut Hub,
    client: u64,
    session: Option<&str>,
    waiting: bool,
    out: &mut Out,
) {
    let shared_tids: Vec<String> = hub
        .workers
        .values()
        .filter(|w| w.is_shared)
        .map(|w| w.target_id.clone())
        .collect();
    for wtid in shared_tids {
        attach_shared_worker(hub, &wtid, client, session, true, waiting, true, out);
    }
}

/// Detach auto-attached sessions scoped to `(client, parent)`.
pub(super) fn detach_scoped_auto_sessions(
    hub: &mut Hub,
    client: u64,
    parent: Option<&str>,
    pages_only: bool,
    out: &mut Out,
) {
    let made: Vec<String> = hub
        .sessions
        .values()
        .filter(|slot| {
            slot.client == client
                && slot.auto
                && slot.parent.as_deref() == parent
                && (!pages_only || matches!(slot.attached, Attached::Page(_) | Attached::Tab(_)))
        })
        .map(|slot| slot.id.clone())
        .collect();
    for sid in made {
        hub.detach(&sid, client, out);
    }
}

/// Handle `__diting_worker_destroyed` from `media_hook.js`.
pub(super) fn on_worker_destroyed(hub: &mut Hub, parent_target: &str, params: &Value) {
    let wid = params.get("wid").and_then(Value::as_str).unwrap_or("");
    if wid.is_empty() {
        return;
    }
    let doomed: Vec<String> = hub
        .workers
        .values()
        .filter(|w| w.parent_target == parent_target && w.wid == wid)
        .map(|w| w.target_id.clone())
        .collect();
    if doomed.is_empty() {
        return;
    }
    let mut out = Out::default();
    destroy_workers(hub, &doomed, 0, &mut out);
    super::hub::drain_spill(out.spill);
}

/// Destroy all dedicated workers belonging to `parent_target`, and drop
/// `parent_target` from any SharedWorker's client set (destroying a
/// SharedWorker only once its last client closes).
pub(super) fn destroy_page_workers(hub: &mut Hub, parent_target: &str, local: u64, out: &mut Out) {
    let mut doomed: Vec<String> = Vec::new();
    for w in hub.workers.values_mut() {
        if w.is_shared {
            w.clients.remove(parent_target);
            w.client_wids.remove(parent_target);
            if w.clients.is_empty() {
                doomed.push(w.target_id.clone());
            }
        } else if w.parent_target == parent_target {
            doomed.push(w.target_id.clone());
        }
    }
    if !doomed.is_empty() {
        destroy_workers(hub, &doomed, local, out);
    }
}

fn destroy_workers(hub: &mut Hub, worker_tids: &[String], local: u64, out: &mut Out) {
    let doomed: std::collections::HashSet<&str> = worker_tids.iter().map(String::as_str).collect();
    let victim_sids: Vec<SessionSlot> = hub
        .sessions
        .values()
        .filter(|s| matches!(&s.attached, Attached::Worker(id) if doomed.contains(id.as_str())))
        .cloned()
        .collect();
    for s in &victim_sids {
        hub.sessions.remove(&s.id);
    }
    for s in &victim_sids {
        let target_id = s.attached.id().to_string();
        let parent_level = s
            .parent
            .as_deref()
            .and_then(|pid| hub.sessions.get(pid).map(|_| hub.level(Some(pid))))
            .unwrap_or(None);
        deliver(
            hub,
            out,
            local,
            (s.client, parent_level),
            "Target.detachedFromTarget",
            json!({
                "sessionId": s.id,
                "targetId": target_id,
            }),
        );
    }
    let discoverers: Vec<u64> = hub
        .clients
        .iter()
        .filter(|(_, c)| c.discover)
        .map(|(&cid, _)| cid)
        .collect();
    for tid in worker_tids {
        if hub.workers.remove(tid).is_some() {
            for &cid in &discoverers {
                deliver(
                    hub,
                    out,
                    local,
                    (cid, None),
                    "Target.targetDestroyed",
                    json!({ "targetId": tid }),
                );
            }
        }
    }
}

/// `Target.setAutoAttach` at a page session level: records worker auto-attach
/// preferences and attaches any already-live workers on this page.
pub(super) async fn page_auto_attach(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let auto_attach = super::params::boolean(params, "autoAttach")?;
    let wait = super::params::boolean(params, "waitForDebuggerOnStart")?;
    let flatten = optional_boolean(params, "flatten")?.unwrap_or(true);
    let allow_worker = super::inspector_extra::filter_allows(params, "worker");
    let mut out = Out::default();
    let mut guard = hub.lock().await;
    let (client, target_id) = match guard.sessions.get_mut(session) {
        Some(slot) => {
            slot.page_auto_attach = auto_attach;
            slot.page_auto_attach_wait = wait;
            slot.page_auto_attach_flatten = flatten;
            slot.page_auto_attach_worker = allow_worker;
            (slot.client, slot.attached.id().to_string())
        }
        None => return Err(Failure::UnknownSession),
    };
    if auto_attach && allow_worker {
        let existing: Vec<String> = guard
            .workers
            .values()
            .filter(|w| !w.is_shared && w.parent_target == target_id)
            .map(|w| w.target_id.clone())
            .collect();
        for wtid in existing {
            attach_worker_to_session(&mut guard, &wtid, session, client, &mut out);
        }
    } else if !auto_attach {
        let made: Vec<String> = guard
            .sessions
            .values()
            .filter(|s| s.client == client && s.auto && s.parent.as_deref() == Some(session))
            .map(|s| s.id.clone())
            .collect();
        for sid in made {
            guard.detach(&sid, client, &mut out);
        }
    }
    out.frames.push(ok(id, Some(session), json!({})));
    Ok(out)
}

/// Dispatch CDP commands sent to a worker session (`Attached::Worker`).
pub(super) async fn dispatch(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let on = Some(session);
    match method {
        "Runtime.enable" => {
            let mut out = Out::default();
            let mut guard = hub.lock().await;
            let worker_tid = match guard.sessions.get_mut(session) {
                Some(slot) => {
                    slot.runtime_on = true;
                    slot.attached.id().to_string()
                }
                None => return Err(Failure::UnknownSession),
            };
            if let Some(w) = guard.workers.get(&worker_tid).cloned() {
                let level = guard.level(Some(session));
                deliver(
                    &guard,
                    &mut out,
                    client,
                    (client, level),
                    "Runtime.executionContextCreated",
                    json!({
                        "context": {
                            "id": w.world_id,
                            "origin": origin_of(&w.url),
                            "name": "",
                            "uniqueId": format!("worker-{}-{}", w.target_id, w.world_id),
                            "auxData": {
                                "isDefault": true,
                                "type": "default",
                            },
                        }
                    }),
                );
            }
            out.frames.push(ok(id, on, json!({})));
            Ok(out)
        }
        "Runtime.disable" => {
            if let Some(slot) = hub.lock().await.sessions.get_mut(session) {
                slot.runtime_on = false;
            }
            Ok(ack(id, session))
        }
        "Runtime.runIfWaitingForDebugger" => {
            if let Some(slot) = hub.lock().await.sessions.get_mut(session) {
                slot.waiting_for_debugger = false;
            }
            Ok(ack(id, session))
        }
        "Runtime.evaluate" | "Runtime.callFunctionOn" => {
            eval_worker(hub, client, id, session, method, params).await
        }
        "Runtime.terminateExecution" => {
            let target_key = {
                let guard = hub.lock().await;
                let tid = guard
                    .sessions
                    .get(session)
                    .map(|s| s.attached.id().to_string())
                    .ok_or(Failure::UnknownSession)?;
                let w = guard
                    .workers
                    .get(&tid)
                    .ok_or_else(|| Failure::from("Worker target gone"))?;
                let engine = guard
                    .pages
                    .get(&w.parent_target)
                    .map(|p| p.engine_session.clone())
                    .ok_or_else(|| Failure::from("Worker parent page gone"))?;
                if w.is_shared {
                    engine
                } else {
                    format!("{engine}#worker:{}", w.wid)
                }
            };
            // Delay termination by a few milliseconds so this IO ack frame
            // flushes onto the client WebSocket strictly ahead of the
            // terminated active evaluation and its queued Main followers.
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                crate::session::pause_eval::terminate_execution(&target_key);
            });
            Ok(ack(id, session))
        }
        "Network.enable" => {
            if let Some(slot) = hub.lock().await.sessions.get_mut(session) {
                slot.network_on = true;
            }
            Ok(ack(id, session))
        }
        "Network.disable" => {
            if let Some(slot) = hub.lock().await.sessions.get_mut(session) {
                slot.network_on = false;
            }
            Ok(ack(id, session))
        }
        "Runtime.releaseObject"
        | "Runtime.releaseObjectGroup"
        | "Fetch.enable"
        | "Fetch.disable"
        | "Log.enable"
        | "Log.disable"
        | "Debugger.enable"
        | "Debugger.disable"
        | "Debugger.setAsyncCallStackDepth"
        | "Target.setAutoAttach"
        | "Page.enable"
        | "Page.disable" => Ok(ack(id, session)),
        "Target.getTargetInfo" => {
            let guard = hub.lock().await;
            let tid = guard
                .sessions
                .get(session)
                .map(|s| s.attached.id().to_string())
                .ok_or(Failure::UnknownSession)?;
            let w = guard
                .workers
                .get(&tid)
                .ok_or_else(|| Failure::from("Worker target gone"))?;
            Ok(Out::from_frames(vec![ok(
                id,
                on,
                json!({ "targetInfo": worker_info(w, true) }),
            )]))
        }
        _ => Err(Failure::NotFound(method.to_string())),
    }
}

async fn eval_worker(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let (worker, engine) = {
        let guard = hub.lock().await;
        let tid = guard
            .sessions
            .get(session)
            .map(|s| s.attached.id().to_string())
            .ok_or(Failure::UnknownSession)?;
        let w = guard
            .workers
            .get(&tid)
            .cloned()
            .ok_or_else(|| Failure::from("Worker target gone"))?;
        let eng = guard
            .pages
            .get(&w.parent_target)
            .map(|p| p.engine_session.clone())
            .ok_or_else(|| Failure::from("Worker parent page gone"))?;
        (w, eng)
    };

    let await_promise = optional_boolean(params, "awaitPromise")?.unwrap_or(false);
    let (expr, is_call, args_json) = if method == "Runtime.evaluate" {
        (string(params, "expression")?.to_string(), false, json!([]))
    } else {
        let decl = optional_string(params, "functionDeclaration")?
            .ok_or_else(|| invalid("functionDeclaration required"))?
            .to_string();
        let args: Vec<Value> = params
            .get("arguments")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|a| a.get("value").cloned().unwrap_or(Value::Null))
                    .collect()
            })
            .unwrap_or_default();
        (decl, true, Value::Array(args))
    };

    let payload = if !worker.is_shared {
        let args_str = serde_json::to_string(&args_json).unwrap_or_else(|_| "[]".into());
        let rx_res = send_command(&engine, |reply| SessionCommand::StartWorkerEval {
            wid: worker.wid.clone(),
            expr: expr.clone(),
            is_call,
            args_json: args_str,
            await_promise,
            reply,
        })
        .await;
        match rx_res {
            Ok(worker_rx) => {
                match tokio::time::timeout(std::time::Duration::from_secs(10), worker_rx).await {
                    Ok(Ok(Ok(json_str))) => {
                        serde_json::from_str::<Value>(&json_str).unwrap_or(Value::Null)
                    }
                    Ok(Ok(Err(err_msg))) => json!({
                        "ok": false,
                        "error": err_msg,
                        "logs": [],
                    }),
                    Ok(Err(_)) => json!({
                        "ok": false,
                        "error": "Worker terminated",
                        "logs": [],
                    }),
                    Err(_) => json!({
                        "ok": false,
                        "error": "Worker evaluation timed out",
                        "logs": [],
                    }),
                }
            }
            Err(err) => {
                let msg = super::session_msg(err);
                if msg == "Worker terminated" {
                    json!({ "ok": false, "error": msg, "logs": [] })
                } else {
                    return Err(super::runtime::engine_failure(msg));
                }
            }
        }
    } else {
        let wid_lit = serde_json::to_string(&worker.wid).unwrap_or_else(|_| "\"\"".into());
        let expr_lit = serde_json::to_string(&expr).unwrap_or_else(|_| "\"\"".into());
        let args_lit = serde_json::to_string(&args_json).unwrap_or_else(|_| "[]".into());
        let script = format!(
            "globalThis.__diting_worker_eval({wid_lit}, {expr_lit}, {is_call}, {args_lit}, {await_promise})"
        );
        let (outcome, _, _, _) = send_command(&engine, |reply| SessionCommand::EvalRemote {
            script,
            await_promise,
            return_by_value: true,
            timeout_ms: Some(10_000),
            reply,
        })
        .await
        .map_err(|err| super::runtime::engine_failure(super::session_msg(err)))?;
        outcome.info.value.unwrap_or(Value::Null)
    };
    let mut out = Out::default();

    // Emit worker console calls ONLY on worker sessions with Runtime.enable.
    if let Some(logs) = payload.get("logs").and_then(Value::as_array) {
        if !logs.is_empty() {
            let guard = hub.lock().await;
            let ts = now_secs() * 1000.0;
            let listeners: Vec<(u64, Option<String>)> = guard
                .sessions
                .values()
                .filter(|s| {
                    s.runtime_on
                        && matches!(&s.attached, Attached::Worker(tid) if tid == &worker.target_id)
                })
                .map(|s| (s.client, guard.level(Some(&s.id))))
                .collect();
            for entry in logs {
                let kind = entry.get("type").and_then(Value::as_str).unwrap_or("log");
                let args: Vec<Value> = entry
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().map(js_val_to_remote_object).collect())
                    .unwrap_or_default();
                let ev = json!({
                    "type": kind,
                    "args": args,
                    "executionContextId": worker.world_id,
                    "timestamp": ts,
                });
                for (cid, level) in &listeners {
                    deliver(
                        &guard,
                        &mut out,
                        client,
                        (*cid, level.clone()),
                        "Runtime.consoleAPICalled",
                        ev.clone(),
                    );
                }
            }
        }
    }

    let body = if payload.get("ok").and_then(Value::as_bool) == Some(false) {
        let msg = payload
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Error");
        json!({
            "result": {
                "type": "object",
                "subtype": "error",
                "className": "Error",
                "description": msg,
            },
            "exceptionDetails": {
                "exceptionId": 1,
                "text": "Uncaught",
                "lineNumber": 0,
                "columnNumber": 0,
                "exception": {
                    "type": "object",
                    "subtype": "error",
                    "className": "Error",
                    "description": msg,
                },
            },
        })
    } else if payload.get("isUndefined").and_then(Value::as_bool) == Some(true) {
        json!({ "result": { "type": "undefined" } })
    } else {
        let v = payload.get("value").cloned().unwrap_or(Value::Null);
        json!({ "result": js_val_to_remote_object(&v) })
    };

    out.frames.push(ok(id, Some(session), body));
    Ok(out)
}

fn js_val_to_remote_object(v: &Value) -> Value {
    match v {
        Value::Null => json!({ "type": "object", "subtype": "null", "value": null }),
        Value::Bool(b) => json!({ "type": "boolean", "value": b }),
        Value::Number(n) => json!({ "type": "number", "value": n, "description": n.to_string() }),
        Value::String(s) => json!({ "type": "string", "value": s }),
        Value::Array(_) | Value::Object(_) => json!({
            "type": "object",
            "value": v,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_worker_origin_rejects_cross_origin_and_opaque_urls() {
        assert_eq!(
            worker_url_origin("https://a.example:443/w.js"),
            Some("https://a.example".to_string())
        );
        assert_eq!(
            worker_url_origin("https://a.example/other.js"),
            Some("https://a.example".to_string())
        );
        assert_ne!(
            worker_url_origin("https://a.example/w.js"),
            worker_url_origin("https://b.example/w.js")
        );
        assert_eq!(worker_url_origin("data:text/javascript,1"), None);
        assert_eq!(
            worker_url_origin("blob:https://a.example/uuid"),
            Some("https://a.example".to_string())
        );
        assert_ne!(
            worker_url_origin("blob:https://a.example/uuid"),
            worker_url_origin("blob:https://b.example/uuid")
        );
    }
}
