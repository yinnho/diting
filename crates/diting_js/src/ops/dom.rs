// DOM 命令 dispatch 脊柱：op_dom 分诊 + 写路径布局失效 + attachShadow — split out of the god file (ratchet, #75).

#[cfg(feature = "screenshot")]
use diting_dom::NodeData;
use diting_dom::NodeId;
use diting_ops::diting_op;
use diting_runtime::op_glue::{EncodeError, ToV8Object};
use diting_runtime::state::OpState;

#[cfg(feature = "screenshot")]
use super::dom_style::{
    attr_write_is_layout_inert, hit_test_point_impl, style_write_is_paint_only,
};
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

/// Node-id args that fail to parse must NOT silently become node 0 (the
/// document root) — a fake-receiver call would otherwise wipe the whole document.
#[cfg(feature = "screenshot")]
pub(crate) fn parse_nid(s: &str) -> Option<NodeId> {
    s.parse::<u32>().ok().map(NodeId::new)
}

#[cfg_attr(not(feature = "screenshot"), allow(unused_variables))]
pub(super) fn set_viewport_shared(gs: &SharedState, w: f32, h: f32) {
    #[cfg(feature = "screenshot")]
    if w.is_finite() && w > 0.0 && h.is_finite() && h > 0.0 {
        let mut gs = gs.borrow_mut();
        gs.viewport = (w, h);
        gs.drop_layout();
    }
}

#[cfg_attr(not(feature = "screenshot"), allow(unused_variables))]
pub(super) fn set_media_env_shared(
    gs: &SharedState,
    features: Vec<(String, String)>,
    is_print: bool,
) {
    #[cfg(feature = "screenshot")]
    {
        let media_type = if is_print {
            diting_css::CssMediaType::Print
        } else {
            diting_css::CssMediaType::Screen
        };
        let mut gs = gs.borrow_mut();
        gs.media_type = media_type;
        gs.media_overrides.features = features;
        gs.drop_layout();
    }
}

#[cfg_attr(not(feature = "screenshot"), allow(unused_variables))]
#[allow(clippy::too_many_arguments)]
pub(super) fn add_css_transition_shared(
    gs: &SharedState,
    nid: i32,
    prop: &str,
    from_s: &str,
    to_s: &str,
    duration_ms: f64,
    delay_ms: f64,
    easing_s: &str,
) {
    #[cfg(feature = "screenshot")]
    {
        if nid < 0 {
            return;
        }
        let nid = NodeId::new(nid as u32);
        let prop = prop.to_ascii_lowercase();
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
        let (Some(from), Some(to)) = (parse_val(&prop, from_s), parse_val(&prop, to_s)) else {
            return;
        };
        let duration = (duration_ms as f32) / 1000.0;
        let delay = (delay_ms as f32) / 1000.0;
        if !duration.is_finite()
            || duration < 0.0
            || !delay.is_finite()
            || delay < 0.0
            || duration + delay <= 0.0
        {
            return;
        }
        let easing = diting_css::parse_easing_token(easing_s)
            .unwrap_or(diting_css::Easing::CubicBezier(0.25, 0.1, 0.25, 1.0));
        let gs = gs.borrow_mut();
        let mut list = gs.css_transitions.borrow_mut();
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
    }
}

/// The set_attribute arm of layout invalidation triage (Phase 5 刀11).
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
