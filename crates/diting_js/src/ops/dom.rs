// DOM 布局/滚轴/视口/baseURL/hitTest 脊柱 — split out of the god file (ratchet, #75).

use diting_dom::{DomTree, NodeId};
use diting_ops::diting_op;
use diting_runtime::op_glue::{EncodeError, ToV8Object};
use diting_runtime::state::OpState;

#[cfg(feature = "screenshot")]
use super::dom_style::{attr_write_is_layout_inert, style_write_is_paint_only};
use super::{JsState, SharedState};

pub(super) fn document_base_url_impl(gs: &JsState, dom: &DomTree) -> String {
    let base = if dom.may_have_base() {
        dom.query_selector("base[href]")
            .ok()
            .flatten()
            .and_then(|nid| {
                dom.get_node(nid)
                    .and_then(|n| n.get_attribute("href").map(|v| v.to_string()))
            })
    } else {
        None
    };
    let doc_url = gs.document.url();
    let folded = base.and_then(|href| {
        let doc = url::Url::parse(&doc_url).ok()?;
        let u = doc.join(&href).ok()?;
        gs.csp
            .borrow()
            .allows_base_uri(Some(&doc), &u)
            .then(|| u.to_string())
    });
    folded.unwrap_or(doc_url)
}

#[cfg(feature = "screenshot")]
pub(super) fn remove_attr_layout_triage_ref(
    gsr: &JsState,
    dom: &DomTree,
    nid: NodeId,
    name: &str,
    has_ns: bool,
) {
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
    plural: bool,
) -> Result<NullableNodeIdList, diting_runtime::JsErrorBox> {
    #[cfg(feature = "screenshot")]
    {
        let gs = state.borrow::<SharedState>().clone();
        let gs = gs.borrow();
        let Some(dom) = &gs.dom else {
            return Ok(NullableNodeIdList(None));
        };
        Ok(NullableNodeIdList(
            super::hit_test::hit_test_point_mode_impl(&gs, dom, x as f32, y as f32, plural),
        ))
    }
    #[cfg(not(feature = "screenshot"))]
    {
        let _ = (state, x, y, plural);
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
                "left" | "top" | "right" | "bottom" | "width" | "height" => {
                    let t = s.trim();
                    let num_s = t.strip_suffix("px").unwrap_or(t);
                    num_s
                        .trim()
                        .parse::<f32>()
                        .ok()
                        .filter(|n| n.is_finite())
                        .map(diting_css::TransitionValue::LengthPx)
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
        let mut starts = gs.css_transition_live_starts.borrow_mut();
        let mut idx = 0usize;
        while idx < list.len() {
            if list[idx].nid == nid.raw() as usize && list[idx].property == prop {
                list.remove(idx);
                if idx < starts.len() {
                    starts.remove(idx);
                }
            } else {
                idx += 1;
            }
        }
        if list.len() >= 256 {
            list.remove(0);
            if !starts.is_empty() {
                starts.remove(0);
            }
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
        starts.push(std::time::Instant::now());
        gs.has_css_transitions.set(true);
        drop(starts);
        drop(list);
        gs.drop_paint_only();
    }
}

/// Rebase registered transitions against their monotonic live start instants
/// when rendering in live mode (`css_time.is_none()`), leaving the stored
/// `CssTransition::start` (`0.0`) untouched for deterministic `/video` and
/// `-t` screenshot renders.
#[cfg(feature = "screenshot")]
pub(crate) fn live_css_transitions_override(
    gs: &super::state::JsState,
) -> Option<Vec<diting_css::CssTransition>> {
    if gs.css_time.is_some() {
        return None;
    }
    let live_t = gs.live_css_time.get()?;
    let list = gs.css_transitions.borrow();
    if list.is_empty() {
        return None;
    }
    let starts = gs.css_transition_live_starts.borrow();
    let rebased = list
        .iter()
        .enumerate()
        .map(|(i, tr)| {
            let mut c = tr.clone();
            if let Some(started_at) = starts.get(i) {
                c.start = live_t - started_at.elapsed().as_secs_f64();
            }
            c
        })
        .collect();
    Some(rebased)
}

/// The set_attribute arm of layout invalidation triage (Phase 5 刀11).
#[cfg(feature = "screenshot")]
pub(super) fn set_attr_layout_triage_ref(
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
