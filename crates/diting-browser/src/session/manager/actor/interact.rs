//! Interactive session command handlers (`on_click`, `on_input`, `on_set_files`,
//! `on_click_xy`, `on_drag`, `on_scroll`) split from `actor.rs` (ARCHITECTURE.md §6 P2).

use serde_json::Value;
use tokio::sync::oneshot;

use super::super::super::commands::{ScrollDirection, SessionClickResponse};
use super::super::super::interact::{
    click_by_index, click_xy, drag_xy, input_by_index, set_files_by_selector,
};
use super::super::super::record::RecordedAction;
use super::SessionActor;

impl SessionActor {
    pub(super) async fn on_click(
        &mut self,
        index: usize,
        reply: oneshot::Sender<Result<SessionClickResponse, String>>,
    ) {
        let Self {
            page,
            recorder,
            pages_loaded,
            element_map,
            ..
        } = self;
        // A click that changes the page is a page walk and
        // spends the budget; one that only toggles state
        // (a checkbox, a menu) is free.
        let result = match crate::rate::check_page_budget(*pages_loaded) {
            Err(reason) => Err(reason),
            Ok(()) => {
                let before = page.url();
                click_by_index(page, element_map, index)
                    .await
                    .inspect(|resp| {
                        if resp.url != before {
                            *pages_loaded += 1;
                        }
                    })
            }
        };
        recorder.push(RecordedAction::Click {
            index,
            ok: result.is_ok(),
        });
        let _ = reply.send(result);
    }

    pub(super) async fn on_input(
        &mut self,
        index: usize,
        text: String,
        full_events: bool,
        reply: oneshot::Sender<Result<Value, String>>,
    ) {
        let Self {
            page,
            recorder,
            element_map,
            ..
        } = self;
        let result = input_by_index(page, element_map, index, &text, full_events);
        // A filled Enter can submit the form implicitly
        // (#194) and a change listener can navigate by
        // itself — drain the queued navigation so the
        // next command sees the landing page, same
        // contract as the click path.
        let filled = result
            .as_ref()
            .map(|v| v.get("filled").and_then(Value::as_bool).unwrap_or(false))
            .unwrap_or(false);
        if filled {
            let _ = page.process_pending_navigation().await;
        }
        recorder.push(RecordedAction::Input {
            index,
            text,
            ok: filled,
        });
        let _ = reply.send(result);
    }

    pub(super) async fn on_set_files(
        &mut self,
        selector: Option<String>,
        files: Vec<Value>,
        reply: oneshot::Sender<Result<Value, String>>,
    ) {
        let Self { page, recorder, .. } = self;
        let result = set_files_by_selector(page, selector.as_deref(), &files);
        recorder.push(RecordedAction::SetFiles {
            selector,
            names: files
                .iter()
                .filter_map(|f| f.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect(),
            ok: result
                .as_ref()
                .map(|v| v.get("set").and_then(Value::as_bool).unwrap_or(false))
                .unwrap_or(false),
        });
        let _ = reply.send(result);
    }

    pub(super) async fn on_click_xy(
        &mut self,
        x: f64,
        y: f64,
        button: String,
        click_count: u32,
        touch: Option<bool>,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        let Self {
            page,
            recorder,
            pages_loaded,
            touch_emulated,
            ..
        } = self;
        // A coordinate click can navigate exactly like an
        // indexed one, so it spends the same page budget.
        // #236: an eval error in the dispatch chain IS the
        // result — "coordinates accepted" no longer masquerades
        // as "event chain actually dispatched".
        let result = match crate::rate::check_page_budget(*pages_loaded) {
            Err(reason) => Err(reason),
            Ok(()) => {
                let before = page.url();
                match click_xy(page, x, y, &button, click_count, touch, *touch_emulated).await {
                    Err(stage) => Err(format!("click dispatch incomplete: {stage}")),
                    Ok(()) => {
                        let _ = page.process_pending_navigation().await;
                        if page.url() != before {
                            *pages_loaded += 1;
                        }
                        Ok(serde_json::json!({
                            "url": page.url(),
                            "x": x,
                            "y": y,
                        })
                        .to_string())
                    }
                }
            }
        };
        recorder.push(RecordedAction::ClickXY {
            x,
            y,
            ok: result.is_ok(),
        });
        let _ = reply.send(result);
    }

    #[allow(clippy::too_many_arguments)] // one arg per drag protocol field
    pub(super) async fn on_drag(
        &mut self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        steps: u32,
        delay_ms: u64,
        humanize: bool,
        points: Vec<super::super::super::commands::DragWaypoint>,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        let Self {
            page,
            recorder,
            pages_loaded,
            ..
        } = self;
        let steps = steps.clamp(1, 200);
        let delay_ms = delay_ms.min(1000);
        let replayed = points.len();
        let result = match crate::rate::check_page_budget(*pages_loaded) {
            Err(reason) => Err(reason),
            Ok(()) => {
                let before = page.url();
                match drag_xy(
                    page, from_x, from_y, to_x, to_y, steps, delay_ms, humanize, &points,
                )
                .await
                {
                    Err(stage) => Err(format!("drag dispatch incomplete: {stage}")),
                    Ok(()) => {
                        let _ = page.process_pending_navigation().await;
                        if page.url() != before {
                            *pages_loaded += 1;
                        }
                        let mut body = serde_json::json!({
                            "url": page.url(),
                            "from": {"x": from_x, "y": from_y},
                            "to": {"x": to_x, "y": to_y},
                            "steps": if replayed > 0 { replayed as u32 } else { steps },
                            "humanized": humanize,
                        });
                        if replayed > 0 {
                            body["replayed_points"] = serde_json::json!(replayed);
                        }
                        Ok(body.to_string())
                    }
                }
            }
        };
        recorder.push(RecordedAction::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
            steps,
        });
        let _ = reply.send(result);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn on_scroll(
        &mut self,
        dx: f64,
        dy: f64,
        x: Option<f64>,
        y: Option<f64>,
        selector: Option<String>,
        direction: ScrollDirection,
        amount: u32,
        reply: oneshot::Sender<Result<bool, String>>,
    ) {
        let Self { page, recorder, .. } = self;
        let res = super::super::super::interact_actions::scroll_page(page, dx, dy, x, y, selector);
        recorder.push(RecordedAction::Scroll {
            direction: match direction {
                ScrollDirection::Up => "up".to_string(),
                ScrollDirection::Down => "down".to_string(),
            },
            amount,
        });
        let _ = reply.send(res);
    }
}
