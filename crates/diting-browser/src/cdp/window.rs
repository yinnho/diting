//! Browser window bounds state (`Browser.getWindowForTarget`,
//! `Browser.getWindowBounds`, `Browser.setWindowBounds`,
//! `Browser.setContentsSize`) and viewport synchronization.

use std::collections::HashMap;

use serde_json::{json, Value};

use super::params::{
    integer, invalid, invalid_params, kinds, object, optional_integer, optional_string, Kind,
};
use super::{ok, Attached, Failure, Out, SharedHub, CONTEXT_ID};
use crate::session::{send_command, SessionCommand};

const DEFAULT_WINDOW_ID: i64 = 1;
const DEFAULT_WIDTH: i64 = 1280;
const DEFAULT_HEIGHT: i64 = 800;
const MAX_WINDOW_DIM: i64 = 10_000_000;

/// Stored window geometry matching CDP `Browser.Bounds`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WindowBounds {
    pub(super) left: i64,
    pub(super) top: i64,
    pub(super) width: i64,
    pub(super) height: i64,
    pub(super) window_state: String,
}

impl Default for WindowBounds {
    fn default() -> Self {
        Self {
            left: 0,
            top: 0,
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            window_state: "normal".to_string(),
        }
    }
}

impl WindowBounds {
    pub(super) fn to_json(&self) -> Value {
        json!({
            "left": self.left,
            "top": self.top,
            "width": self.width,
            "height": self.height,
            "windowState": self.window_state,
        })
    }

    pub(super) fn is_custom_size(&self) -> bool {
        self.width != DEFAULT_WIDTH || self.height != DEFAULT_HEIGHT
    }
}

/// Optional initial bounds from `Target.createTarget`.
#[derive(Clone, Debug, Default)]
pub(super) struct WindowInit {
    pub(super) left: Option<i64>,
    pub(super) top: Option<i64>,
    pub(super) width: Option<i64>,
    pub(super) height: Option<i64>,
    pub(super) window_state: Option<String>,
}

impl WindowInit {
    pub(super) fn has_any(&self) -> bool {
        self.left.is_some()
            || self.top.is_some()
            || self.width.is_some()
            || self.height.is_some()
            || self.window_state.is_some()
    }
}

#[derive(Clone, Debug)]
struct WindowEntry {
    bounds: WindowBounds,
    targets: Vec<String>,
}

/// Per-hub window table tracking window IDs, bounds, and target bindings.
pub(super) struct WindowStore {
    next_id: i64,
    windows: HashMap<i64, WindowEntry>,
    target_window: HashMap<String, i64>,
    context_windows: HashMap<String, i64>,
}

impl Default for WindowStore {
    fn default() -> Self {
        let mut windows = HashMap::new();
        windows.insert(
            DEFAULT_WINDOW_ID,
            WindowEntry {
                bounds: WindowBounds::default(),
                targets: Vec::new(),
            },
        );
        Self {
            next_id: DEFAULT_WINDOW_ID + 1,
            windows,
            target_window: HashMap::new(),
            context_windows: HashMap::new(),
        }
    }
}

impl WindowStore {
    /// Bind a newly created page target to an existing or fresh window,
    /// returning `(window_id, bounds, sync_viewport)`.
    pub(super) fn bind_target(
        &mut self,
        target_id: &str,
        context_id: &str,
        new_window: bool,
        init: WindowInit,
    ) -> (i64, WindowBounds, bool) {
        let has_init_size = init.width.is_some() || init.height.is_some();
        let wid = if !new_window && !init.has_any() {
            if context_id == CONTEXT_ID {
                DEFAULT_WINDOW_ID
            } else if let Some(&existing) = self.context_windows.get(context_id) {
                if self.windows.contains_key(&existing) {
                    existing
                } else {
                    self.alloc_window(WindowBounds::default(), Some(context_id))
                }
            } else {
                self.alloc_window(WindowBounds::default(), Some(context_id))
            }
        } else if !new_window
            && context_id == CONTEXT_ID
            && self
                .windows
                .get(&DEFAULT_WINDOW_ID)
                .is_some_and(|w| w.targets.is_empty())
        {
            if let Some(entry) = self.windows.get_mut(&DEFAULT_WINDOW_ID) {
                apply_init(&mut entry.bounds, &init);
            }
            DEFAULT_WINDOW_ID
        } else {
            let mut bounds = WindowBounds::default();
            apply_init(&mut bounds, &init);
            let ctx_bind = (context_id != CONTEXT_ID
                && !self.context_windows.contains_key(context_id))
            .then_some(context_id);
            self.alloc_window(bounds, ctx_bind)
        };

        let entry = self.windows.entry(wid).or_insert_with(|| WindowEntry {
            bounds: WindowBounds::default(),
            targets: Vec::new(),
        });
        if !entry.targets.iter().any(|t| t == target_id) {
            entry.targets.push(target_id.to_string());
        }
        self.target_window.insert(target_id.to_string(), wid);
        let bounds = entry.bounds.clone();
        let sync = has_init_size || bounds.is_custom_size();
        (wid, bounds, sync)
    }

    /// Unbind a closed target and reclaim empty non-default windows.
    pub(super) fn unbind_target(&mut self, target_id: &str) {
        let Some(wid) = self.target_window.remove(target_id) else {
            return;
        };
        let mut empty = false;
        if let Some(entry) = self.windows.get_mut(&wid) {
            entry.targets.retain(|t| t != target_id);
            empty = entry.targets.is_empty();
        }
        if empty && wid != DEFAULT_WINDOW_ID {
            self.windows.remove(&wid);
            self.context_windows.retain(|_, v| *v != wid);
        }
    }

    /// Drop context-level window association when `Target.disposeBrowserContext` runs.
    pub(super) fn dispose_context(&mut self, context_id: &str) {
        if let Some(wid) = self.context_windows.remove(context_id) {
            if wid != DEFAULT_WINDOW_ID
                && self
                    .windows
                    .get(&wid)
                    .is_some_and(|entry| entry.targets.is_empty())
            {
                self.windows.remove(&wid);
            }
        }
    }

    pub(super) fn window_for_target(&self, target_id: &str) -> (i64, WindowBounds) {
        let wid = self
            .target_window
            .get(target_id)
            .copied()
            .unwrap_or(DEFAULT_WINDOW_ID);
        let bounds = self
            .windows
            .get(&wid)
            .map(|e| e.bounds.clone())
            .unwrap_or_default();
        (wid, bounds)
    }

    pub(super) fn bounds_of(&self, window_id: i64) -> Option<WindowBounds> {
        self.windows.get(&window_id).map(|e| e.bounds.clone())
    }

    fn alloc_window(&mut self, bounds: WindowBounds, context_id: Option<&str>) -> i64 {
        let wid = self.next_id;
        self.next_id += 1;
        self.windows.insert(
            wid,
            WindowEntry {
                bounds,
                targets: Vec::new(),
            },
        );
        if let Some(ctx) = context_id {
            self.context_windows.insert(ctx.to_string(), wid);
        }
        wid
    }
}

impl super::hub::Hub {
    /// Dispose `Target.createBrowserContext` contexts owned by a disconnecting
    /// client once none of their pages remain attached to other clients.
    pub(super) fn dispose_client_contexts(&mut self, client: u64) -> Vec<String> {
        let doomed: Vec<String> = self
            .contexts
            .iter()
            .filter(|&(ctx, &owner)| {
                owner == client && !self.pages.values().any(|p| p.context == *ctx)
            })
            .map(|(ctx, _)| ctx.clone())
            .collect();
        for ctx in &doomed {
            self.contexts.remove(ctx);
            self.context_jars.remove(ctx);
            self.context_caches.remove(ctx);
            self.context_proxies.remove(ctx);
            self.context_blobs.remove(ctx);
            self.windows.dispose_context(ctx);
        }
        doomed
    }
}

fn apply_init(bounds: &mut WindowBounds, init: &WindowInit) {
    if let Some(left) = init.left {
        bounds.left = left;
    }
    if let Some(top) = init.top {
        bounds.top = top;
    }
    if let Some(width) = init.width {
        bounds.width = width;
    }
    if let Some(height) = init.height {
        bounds.height = height;
    }
    if let Some(ref state) = init.window_state {
        bounds.window_state = state.clone();
    }
}

pub(super) fn parse_window_state(raw: &str) -> Result<String, Failure> {
    match raw {
        "normal" | "minimized" | "maximized" | "fullscreen" => Ok(raw.to_string()),
        _ => Err(invalid("Invalid windowState")),
    }
}

pub(super) fn validate_window_dim(val: i64) -> Result<i64, Failure> {
    if (1..=MAX_WINDOW_DIM).contains(&val) {
        Ok(val)
    } else {
        Err(invalid("Invalid bounds"))
    }
}

/// Sync a page's viewport dimensions to its browser window size (used when
/// `Browser.setWindowBounds`, `Browser.setContentsSize`, or `Target.createTarget`
/// sets explicit dimensions, or when `Emulation.clearDeviceMetricsOverride`
/// returns control to the window).
pub(super) async fn sync_engine_viewport(engine: &str, width: i64, height: i64) {
    let w = width.clamp(1, 16384) as u32;
    let h = height.clamp(1, 16384) as u32;
    let _ = send_command(engine, |reply| SessionCommand::Viewport {
        width: Some(w),
        height: Some(h),
        mobile: false,
        reply,
    })
    .await;
}

/// Restore a target's browser window viewport after `Emulation.clearDeviceMetricsOverride`
/// if its bound window carries a non-default size.
pub(super) async fn restore_window_viewport_if_custom(
    hub: &SharedHub,
    target_id: &str,
    engine: &str,
) -> bool {
    let custom = {
        let guard = hub.lock().await;
        let (_, bounds) = guard.windows.window_for_target(target_id);
        bounds
            .is_custom_size()
            .then_some((bounds.width, bounds.height))
    };
    if let Some((w, h)) = custom {
        sync_engine_viewport(engine, w, h).await;
        true
    } else {
        false
    }
}

/// Handle `Browser.getWindowForTarget`, `Browser.getWindowBounds`,
/// `Browser.setWindowBounds`, and `Browser.setContentsSize`.
pub(super) async fn handle(
    hub: SharedHub,
    id: &Value,
    session: Option<&str>,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    match method {
        "Browser.getWindowForTarget" => {
            let explicit = optional_string(params, "targetId")?;
            let guard = hub.lock().await;
            let (wid, bounds) = if let Some(raw_tid) = explicit {
                let tid = raw_tid.strip_prefix("tab-").unwrap_or(raw_tid);
                if !guard.pages.contains_key(tid) {
                    return Err(Failure::from("No target with given id found"));
                }
                guard.windows.window_for_target(tid)
            } else {
                let session_tid =
                    session.and_then(|sid| match guard.sessions.get(sid).map(|s| &s.attached) {
                        Some(Attached::Page(tid) | Attached::Tab(tid)) => Some(tid.as_str()),
                        _ => None,
                    });
                let resolved_tid = session_tid.or(guard.active_target.as_deref());
                match resolved_tid {
                    Some(tid) if guard.pages.contains_key(tid) => {
                        guard.windows.window_for_target(tid)
                    }
                    _ => (
                        DEFAULT_WINDOW_ID,
                        guard
                            .windows
                            .bounds_of(DEFAULT_WINDOW_ID)
                            .unwrap_or_default(),
                    ),
                }
            };
            Ok(Out::from_frames(vec![ok(
                id,
                session,
                json!({
                    "windowId": wid,
                    "bounds": bounds.to_json(),
                }),
            )]))
        }
        "Browser.getWindowBounds" => {
            let win_id = integer(params, "windowId")?;
            let guard = hub.lock().await;
            let bounds = guard
                .windows
                .bounds_of(win_id)
                .ok_or_else(|| Failure::from("Browser window not found"))?;
            Ok(Out::from_frames(vec![ok(
                id,
                session,
                json!({ "bounds": bounds.to_json() }),
            )]))
        }
        "Browser.setWindowBounds" => {
            let win_id = integer(params, "windowId")?;
            let bounds_val = object(params, "bounds")?.ok_or_else(invalid_params)?;
            kinds(
                bounds_val,
                &[
                    ("left", Kind::Integer),
                    ("top", Kind::Integer),
                    ("width", Kind::Integer),
                    ("height", Kind::Integer),
                    ("windowState", Kind::Text),
                ],
            )?;
            let left = optional_integer(bounds_val, "left")?;
            let top = optional_integer(bounds_val, "top")?;
            let width = optional_integer(bounds_val, "width")?
                .map(validate_window_dim)
                .transpose()?;
            let height = optional_integer(bounds_val, "height")?
                .map(validate_window_dim)
                .transpose()?;
            let window_state = optional_string(bounds_val, "windowState")?
                .map(parse_window_state)
                .transpose()?;
            let has_geom = left.is_some() || top.is_some() || width.is_some() || height.is_some();
            if let Some(ref st) = window_state {
                if st != "normal" && has_geom {
                    return Err(invalid(
                        "The 'minimized', 'maximized' and 'fullscreen' states cannot be combined with 'left', 'top', 'width' or 'height'",
                    ));
                }
            }

            let sync_engines: Vec<(String, i64, i64)> = {
                let mut guard = hub.lock().await;
                let (new_w, new_h, resized, target_ids) = {
                    let entry = guard
                        .windows
                        .windows
                        .get_mut(&win_id)
                        .ok_or_else(|| Failure::from("Browser window not found"))?;
                    let prev_w = entry.bounds.width;
                    let prev_h = entry.bounds.height;
                    if let Some(l) = left {
                        entry.bounds.left = l;
                    }
                    if let Some(t) = top {
                        entry.bounds.top = t;
                    }
                    if let Some(w) = width {
                        entry.bounds.width = w;
                    }
                    if let Some(h) = height {
                        entry.bounds.height = h;
                    }
                    if let Some(st) = window_state {
                        entry.bounds.window_state = st;
                    } else if has_geom {
                        entry.bounds.window_state = "normal".to_string();
                    }
                    let resized = width.is_some()
                        || height.is_some()
                        || entry.bounds.width != prev_w
                        || entry.bounds.height != prev_h;
                    (
                        entry.bounds.width,
                        entry.bounds.height,
                        resized,
                        entry.targets.clone(),
                    )
                };
                if resized {
                    target_ids
                        .into_iter()
                        .filter(|tid| guard.effective_device_metrics(tid).is_none())
                        .filter_map(|tid| {
                            guard
                                .pages
                                .get(&tid)
                                .map(|p| (p.engine_session.clone(), new_w, new_h))
                        })
                        .collect()
                } else {
                    Vec::new()
                }
            };
            for (engine, w, h) in sync_engines {
                sync_engine_viewport(&engine, w, h).await;
            }
            Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
        }
        "Browser.setContentsSize" => {
            let win_id = integer(params, "windowId")?;
            let width = optional_integer(params, "width")?
                .map(validate_window_dim)
                .transpose()?;
            let height = optional_integer(params, "height")?
                .map(validate_window_dim)
                .transpose()?;
            let sync_engines: Vec<(String, i64, i64)> = {
                let mut guard = hub.lock().await;
                let (new_w, new_h, target_ids) = {
                    let entry = guard
                        .windows
                        .windows
                        .get_mut(&win_id)
                        .ok_or_else(|| Failure::from("Browser window not found"))?;
                    if let Some(w) = width {
                        entry.bounds.width = w;
                    }
                    if let Some(h) = height {
                        entry.bounds.height = h;
                    }
                    (
                        entry.bounds.width,
                        entry.bounds.height,
                        entry.targets.clone(),
                    )
                };
                if width.is_some() || height.is_some() {
                    target_ids
                        .into_iter()
                        .filter(|tid| guard.effective_device_metrics(tid).is_none())
                        .filter_map(|tid| {
                            guard
                                .pages
                                .get(&tid)
                                .map(|p| (p.engine_session.clone(), new_w, new_h))
                        })
                        .collect()
                } else {
                    Vec::new()
                }
            };
            for (engine, w, h) in sync_engines {
                sync_engine_viewport(&engine, w, h).await;
            }
            Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
        }
        _ => Err(Failure::NotFound(method.to_string())),
    }
}
