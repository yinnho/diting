// DOM 命令 dispatch 脊柱：op_dom 分诊 + 写路径布局失效 + attachShadow — split out of the god file (ratchet, #75).

#[cfg(feature = "screenshot")]
use diting_dom::NodeData;
use diting_dom::NodeId;
use diting_ops::diting_op;
use diting_runtime::op_glue::{EncodeError, ToV8Object};
use diting_runtime::state::OpState;

use super::dom_cmds::{dom_cmd_create, dom_cmd_mutate};
#[cfg(feature = "screenshot")]
use super::dom_style::{
    attr_write_is_layout_inert, hit_test_point_impl, style_write_is_paint_only,
};
use super::dom_style::{dom_cmd_geometry, dom_cmd_scroll_style, dom_cmd_sheets};
use super::SharedState;

pub(super) fn set_attribute_shared(
    gs: &SharedState,
    nid: i32,
    name: &str,
    value: &str,
    ns: &str,
) -> super::dom_cmds::SetAttrWrite {
    let nid = NodeId::new(nid.max(0) as u32);
    let gsr = gs.borrow();
    let Some(dom) = &gsr.dom else {
        return super::dom_cmds::SetAttrWrite::default();
    };
    #[cfg(feature = "screenshot")]
    set_attr_layout_triage_ref(&gsr, dom, nid, name, value, ns);
    let ns_opt = if ns.is_empty() { None } else { Some(ns) };
    super::dom_cmds::set_attribute_impl(&gsr, dom, nid, name, value, ns_opt)
}

pub(super) fn remove_attribute_shared(
    gs: &SharedState,
    nid: i32,
    name: &str,
    has_ns: bool,
    ns: &str,
) -> super::dom_cmds::SetAttrWrite {
    let nid = NodeId::new(nid.max(0) as u32);
    let gsr = gs.borrow();
    let Some(dom) = &gsr.dom else {
        return super::dom_cmds::SetAttrWrite::default();
    };
    #[cfg(feature = "screenshot")]
    {
        if !dom.is_connected(nid) {
            gsr.drop_iframe_layout();
        } else {
            let present = has_ns
                || dom
                    .with_node(nid, |n| n.get_attribute(name).is_some())
                    .unwrap_or(false);
            if present {
                let inert = {
                    let names = gsr.attr_selector_names.borrow();
                    attr_write_is_layout_inert(name, names.as_ref())
                };
                if !inert {
                    if name.eq_ignore_ascii_case("class") || name.eq_ignore_ascii_case("id") {
                        gsr.drop_paint_only();
                    } else {
                        gsr.drop_layout();
                    }
                }
            }
        }
    }
    let ns_opt = if ns.is_empty() { None } else { Some(ns) };
    super::dom_cmds::remove_attribute_impl(&gsr, dom, nid, name, has_ns, ns_opt)
}

pub(super) fn set_text_content_shared(gs: &SharedState, nid: i32, text: &str) -> bool {
    let nid = NodeId::new(nid.max(0) as u32);
    let gs = gs.borrow();
    let Some(dom) = &gs.dom else {
        return false;
    };
    #[cfg(feature = "screenshot")]
    {
        if !dom.is_connected(nid) {
            gs.drop_iframe_layout();
        } else {
            let same = dom
                .with_node(nid, |n| match &n.data {
                    NodeData::Text { contents } => contents == text,
                    _ => false,
                })
                .unwrap_or(false);
            if !same {
                gs.drop_layout();
            }
        }
    }
    super::dom_cmds::set_text_content_impl(&gs, dom, nid, text)
}

pub(super) fn get_scroll_axis_shared(
    gs: &SharedState,
    nid: i32,
    is_root: bool,
    y_axis: bool,
) -> f64 {
    let gs = gs.borrow();
    #[cfg(feature = "screenshot")]
    if is_root {
        return (if y_axis {
            gs.scroll_offset.1
        } else {
            gs.scroll_offset.0
        }) as f64;
    }
    #[cfg(not(feature = "screenshot"))]
    let _ = is_root;
    let Some(dom) = &gs.dom else {
        return 0.0;
    };
    dom.node_scroll(NodeId::new(nid.max(0) as u32))[usize::from(y_axis)] as f64
}

pub(super) fn set_scroll_axis_shared(
    gs: &SharedState,
    nid: i32,
    is_root: bool,
    val: f64,
    y_axis: bool,
) -> bool {
    let nv = if val.is_finite() && val > 0.0 {
        val as f32
    } else {
        0.0
    };
    #[cfg(feature = "screenshot")]
    if is_root {
        let mut gs = gs.borrow_mut();
        let slot = if y_axis {
            &mut gs.scroll_offset.1
        } else {
            &mut gs.scroll_offset.0
        };
        let changed = *slot != nv;
        *slot = nv;
        return changed;
    }
    #[cfg(not(feature = "screenshot"))]
    let _ = is_root;
    let gs = gs.borrow();
    let Some(dom) = &gs.dom else {
        return false;
    };
    let id = NodeId::new(nid.max(0) as u32);
    let cur = dom.node_scroll(id);
    if cur[usize::from(y_axis)] == nv {
        return false;
    }
    if y_axis {
        dom.set_node_scroll(id, cur[0], nv);
    } else {
        dom.set_node_scroll(id, nv, cur[1]);
    }
    true
}

pub(super) struct NodeIdList(Vec<i32>);

impl ToV8Object for NodeIdList {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let elements = self
            .0
            .iter()
            .map(|nid| v8::Integer::new(scope, *nid).into())
            .collect::<Vec<v8::Local<v8::Value>>>();
        Ok(v8::Array::new_with_elements(scope, &elements).into())
    }
}

pub(super) struct NullableNodeIdList(Option<Vec<i32>>);

impl ToV8Object for NullableNodeIdList {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        match self.0 {
            Some(ids) => NodeIdList(ids).to_v8_object(scope),
            None => Ok(v8::null(scope).into()),
        }
    }
}

/// Native hit-test for `document.elementFromPoint` / `elementsFromPoint`.
/// Returns front-to-back matching element `NodeId`s when a layout run is
/// available (`screenshot` feature), or `null` to fall back to the JS grid.
#[diting_op]
#[object]
pub(super) fn op_hit_test_point(
    state: &OpState,
    x: f64,
    y: f64,
) -> Result<NullableNodeIdList, deno_error::JsErrorBox> {
    #[cfg(feature = "screenshot")]
    {
        let gs = state.borrow::<SharedState>().clone();
        let gs = gs.borrow();
        let Some(dom) = &gs.dom else {
            return Ok(NullableNodeIdList(None));
        };
        Ok(NullableNodeIdList(hit_test_point_impl(
            &gs, dom, x as f32, y as f32,
        )))
    }
    #[cfg(not(feature = "screenshot"))]
    {
        let _ = (state, x, y);
        Ok(NullableNodeIdList(None))
    }
}

pub(super) fn op_dom_shared_catch(
    shared: &SharedState,
    cmd: String,
    arg1: String,
    arg2: String,
) -> String {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        op_dom_inner(shared, cmd, arg1, arg2)
    }))
    .unwrap_or_else(|_| {
        tracing::error!("op_dom panicked; returning null");
        "null".to_string()
    })
}

pub(super) fn op_dom_inner(gs_rc: &SharedState, cmd: String, arg1: String, arg2: String) -> String {
    #[cfg(feature = "screenshot")]
    drop_layout_on_write(gs_rc, &cmd, &arg1, &arg2);
    let (arg1, arg2) = match dom_cmd_mut_state(gs_rc, &cmd, arg1, arg2) {
        Ok(answer) => return answer,
        Err(args) => args,
    };
    let gs = gs_rc.borrow();
    // The history seed answers without a DOM tree and must survive the
    // no-dom guard: bootstrap reads these to re-seed its history stack
    // before any page script runs (obscura#1105).
    if cmd == "history_pos" {
        return gs.document.history_pos().to_string();
    }
    if cmd == "history_total" {
        return gs.document.history_total().to_string();
    }
    if cmd == "nav_activation" {
        return gs.document.nav_activation();
    }
    if cmd == "history_urls" {
        return gs.document.history_urls();
    }
    let dom = match &gs.dom {
        Some(d) => d,
        None => return "null".to_string(),
    };

    dom_cmd_mutate(&gs, dom, &cmd, arg1, arg2)
        .or_else(|(arg1, arg2)| dom_cmd_create(&gs, dom, &cmd, arg1, arg2))
        .or_else(|(arg1, arg2)| dom_cmd_sheets(&gs, dom, &cmd, arg1, arg2))
        .or_else(|(arg1, arg2)| dom_cmd_geometry(&gs, dom, &cmd, arg1, arg2))
        .or_else(|(arg1, arg2)| dom_cmd_scroll_style(&gs, dom, &cmd, arg1, arg2))
        .unwrap_or_else(|_| "null".into())
}

/// Style/tree writes don't all bump the DomTree epoch (attribute-level
/// mutations don't allocate nodes), so the memoized layout run must be
/// dropped explicitly at the write commands — the bootstrap mirrors
/// this set as _DOM_MUTATION_COMMANDS for its getComputedStyle
/// snapshot epoch, and both sides see the same op_dom traffic through
/// the same choke point.
/// The set_attribute arm of drop_layout_on_write, factored for the typed op
/// (Phase 5 刀11): same decision chain — style byte-identity skips all
/// invalidation, transform/opacity-only style writes and class/id writes
/// drop paint but keep the solve, inert attributes skip unless a loaded
/// selector references the name, everything else drops layout. Runs
/// pre-write: the identity/paint diffs read the OLD attribute still on the
/// node. The value here is the clean typed argument — the legacy packed
/// wire's trailing NUL-namespace tail never corrupts the style compare.
#[cfg(feature = "screenshot")]
fn set_attr_layout_triage_ref(
    gsr: &super::state::JsState,
    dom: &diting_dom::DomTree,
    nid: NodeId,
    name: &str,
    value: &str,
    ns: &str,
) {
    if !gsr.has_layout_observers() {
        return;
    }
    if !dom.is_connected(nid) {
        gsr.drop_iframe_layout();
        return;
    }
    let is_style = name.eq_ignore_ascii_case("style");
    let paint_only = if ns.is_empty() {
        let (unchanged, po) = dom
            .with_node(nid, |n| {
                let old = n.get_attribute(name);
                if old == Some(value) {
                    (true, false)
                } else if is_style {
                    (false, style_write_is_paint_only(old, Some(value)))
                } else {
                    (false, false)
                }
            })
            .unwrap_or((false, false));
        if unchanged {
            return;
        }
        po
    } else {
        is_style && style_write_is_paint_only(None, Some(value))
    };
    let inert = {
        let names = gsr.attr_selector_names.borrow();
        attr_write_is_layout_inert(name, names.as_ref())
    };
    let class_or_id = name.eq_ignore_ascii_case("class") || name.eq_ignore_ascii_case("id");
    if !inert {
        if paint_only || class_or_id {
            gsr.drop_paint_only();
        } else {
            gsr.drop_layout();
        }
    }
}

#[cfg(feature = "screenshot")]
pub(super) fn drop_layout_on_write(gs: &SharedState, cmd: &str, arg1: &str, _arg2: &str) {
    if cmd == "set_contextual_fragment" {
        let gsr = gs.borrow();
        let connected = arg1
            .split(':')
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .map(NodeId::new)
            .is_some_and(|nid| gsr.dom.as_ref().is_some_and(|d| d.is_connected(nid)));
        if connected {
            gsr.drop_layout();
        } else {
            gsr.drop_iframe_layout();
        }
        return;
    }
    if matches!(cmd, "set_focused" | "set_selection") {
        gs.borrow().drop_layout();
    }
}

/// `op_dom` commands that write shared state through a mutable borrow
/// (viewport, media env, root scroll, CSS clock, transition registry), so
/// they answer before the read-only borrow the families share.
#[cfg_attr(not(feature = "screenshot"), allow(unused_variables))]
pub(super) fn dom_cmd_mut_state(gs: &SharedState, cmd: &str, arg1: String, arg2: String) -> DomCmd {
    // Persona viewport: needs a mutable borrow, so it runs before the main
    // read-only `gs` alias below (same pattern as set_document_title).
    #[cfg(feature = "screenshot")]
    if cmd == "set_viewport" {
        let w = arg1.parse::<f32>().unwrap_or(1920.0);
        let h = arg2.parse::<f32>().unwrap_or(1000.0);
        if w.is_finite() && w > 0.0 && h.is_finite() && h > 0.0 {
            let mut gs = gs.borrow_mut();
            gs.viewport = (w, h);
            // Any rects memoized under the old ICB are stale now.
            gs.drop_layout();
        }
        return Ok("ok".into());
    }
    // Emulated media environment from CDP `Emulation.setEmulatedMedia`
    // (Playwright's page.emulateMedia). The bootstrap recomputes its
    // matchMedia tables first and then pushes the same pairs here, so the
    // cascade face and the script face flip together; @media arms re-parse
    // on the next layout run.
    #[cfg(feature = "screenshot")]
    if cmd == "set_media_env" {
        let features: Vec<(String, String)> = serde_json::from_str(&arg1).unwrap_or_default();
        let media_type = if arg2.eq_ignore_ascii_case("print") {
            diting_css::CssMediaType::Print
        } else {
            diting_css::CssMediaType::Screen
        };
        {
            let mut gs = gs.borrow_mut();
            gs.media_type = media_type;
            gs.media_overrides.features = features;
            gs.drop_layout();
        }
        return Ok("ok".into());
    }
    // Transition registry (JS face detects the trigger and hands us the
    // before/after computed values). The a2 slot carries a JSON blob —
    // _domRaw only forwards two args. start=0 on the video timeline: page
    // scripts run once during settle, so a registered transition plays from
    // the pump's t=0. Live screenshots keep css_time=None and the sampler
    // no-ops (end state stands) — the settled-posture collapse.
    #[cfg(feature = "screenshot")]
    if cmd == "add_css_transition" {
        let Some(nid) = arg1.parse::<u32>().ok().map(NodeId::new) else {
            return Ok("ok".into());
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&arg2) else {
            return Ok("ok".into());
        };
        let Some(prop) = v
            .get("prop")
            .and_then(|x| x.as_str())
            .map(|s| s.to_ascii_lowercase())
        else {
            return Ok("ok".into());
        };
        let parse_val = |name: &str, s: &str| -> Option<diting_css::TransitionValue> {
            match name {
                "opacity" => s
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .map(|n| diting_css::TransitionValue::Opacity(n.clamp(0.0, 1.0))),
                "color" | "background-color" => diting_css::parse_color(s).map(|c| {
                    diting_css::TransitionValue::Color([
                        c.0 as f32, c.1 as f32, c.2 as f32, c.3 as f32,
                    ])
                }),
                // The computed snapshot is "none" or a `matrix(...)` string;
                // `none` maps to the identity-side arm of lerp_transform so
                // none↔matrix transitions still interpolate. A percentage
                // translate has no used value at snapshot time (the computed
                // table omits it) and fails to parse — no transition.
                "transform" => {
                    let s = s.trim();
                    if s == "none" || s.is_empty() {
                        Some(diting_css::TransitionValue::Transform(None))
                    } else {
                        diting_css::parse_transform(s)
                            .map(|t| diting_css::TransitionValue::Transform(Some(t)))
                    }
                }
                _ => None,
            }
        };
        let (Some(from), Some(to)) = (
            v.get("from")
                .and_then(|x| x.as_str())
                .and_then(|s| parse_val(&prop, s)),
            v.get("to")
                .and_then(|x| x.as_str())
                .and_then(|s| parse_val(&prop, s)),
        ) else {
            return Ok("ok".into());
        };
        let duration = (v.get("duration").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32) / 1000.0;
        let delay = (v.get("delay").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32) / 1000.0;
        if !duration.is_finite()
            || duration < 0.0
            || !delay.is_finite()
            || delay < 0.0
            || duration + delay <= 0.0
        {
            return Ok("ok".into());
        }
        let easing = v
            .get("easing")
            .and_then(|x| x.as_str())
            .and_then(diting_css::parse_easing_token)
            .unwrap_or(diting_css::Easing::CubicBezier(0.25, 0.1, 0.25, 1.0));
        let gs = gs.borrow_mut();
        let mut list = gs.css_transitions.borrow_mut();
        // A re-trigger on the same (node, property) replaces the pending
        // entry; the cap bounds a page that spams writes every frame.
        list.retain(|tr| !(tr.nid == nid.raw() as usize && tr.property == prop));
        if list.len() >= 256 {
            list.remove(0);
        }
        list.push(diting_css::CssTransition {
            nid: nid.raw() as usize,
            property: prop,
            from,
            to,
            start: 0.0,
            duration,
            delay,
            easing,
        });
        drop(list);
        gs.drop_paint_only();
        return Ok("ok".into());
    }
    Err((arg1, arg2))
}

/// One `op_dom` family's answer, or the args handed back: not this
/// family's command, the dispatcher tries the next one.
pub(crate) type DomCmd = Result<String, (String, String)>;

/// Node-id args that fail to parse must NOT silently become node 0 (the
/// document root) — a fake-receiver call like
/// `Element.prototype.setHTMLUnsafe.call({})` would otherwise wipe the
/// whole document. Mutating commands no-op on an invalid id.
pub(crate) fn parse_nid(s: &str) -> Option<NodeId> {
    s.parse::<u32>().ok().map(NodeId::new)
}
