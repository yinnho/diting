//! Concrete [`diting_webidl::layout_host::LayoutStyleHost`] implementation backed by
//! [`SharedState`], bridging Layout, Style, Document, Font, and Stylesheet
//! state into `diting_webidl` with zero JSON.

#[cfg(feature = "screenshot")]
#[path = "layout_host_scroll_plan.rs"]
mod scroll_plan;
#[cfg(feature = "screenshot")]
use scroll_plan::scroll_into_view_plan_impl;

use diting_dom::NodeId;
use diting_webidl::layout_host::{
    DomFallbackBoxGeom, DomFontCssRule, DomInnerTextStyle, DomIoStyleProps, HitTestPointResult,
    IframeVpLookup, IoBatchRequest, IoBatchTargetResult, LayoutStyleHost, RegisteredPropReply,
    ScrollIntoViewPlan, TransitionStyleSnap,
};
#[cfg(feature = "screenshot")]
use diting_webidl::layout_host::{DomFallbackFloat, DomFallbackWidth};

use super::SharedState;

pub(crate) struct JsLayoutStyleHost {
    shared: SharedState,
}

impl JsLayoutStyleHost {
    pub(crate) fn new(shared: SharedState) -> Self {
        Self { shared }
    }

    #[inline]
    fn with_dom_or<R>(
        &self,
        default: R,
        f: impl FnOnce(&super::JsState, &diting_dom::DomTree) -> R,
    ) -> R {
        let gs = self.shared.borrow();
        match &gs.dom {
            Some(dom) => f(&gs, dom),
            None => default,
        }
    }

    #[inline]
    fn with_nid_or<R>(
        &self,
        nid: i32,
        default: R,
        f: impl FnOnce(&super::JsState, &diting_dom::DomTree, NodeId) -> R,
    ) -> R {
        if nid < 0 {
            return default;
        }
        self.with_dom_or(default, |gs, dom| f(gs, dom, NodeId::new(nid as u32)))
    }
}

impl LayoutStyleHost for JsLayoutStyleHost {
    fn scroll_pos(&self, nid: i32, is_root: bool) -> (f64, f64) {
        (
            super::dom::get_scroll_axis_shared(&self.shared, nid, is_root, false),
            super::dom::get_scroll_axis_shared(&self.shared, nid, is_root, true),
        )
    }

    fn set_scroll_axis(&self, nid: i32, is_root: bool, y_axis: bool, val: f64) -> bool {
        super::dom::set_scroll_axis_shared(&self.shared, nid, is_root, val, y_axis)
    }

    fn has_layout_observers(&self) -> bool {
        #[cfg(feature = "screenshot")]
        {
            self.shared.borrow().has_layout_observers()
        }
        #[cfg(not(feature = "screenshot"))]
        {
            false
        }
    }

    fn invalidate_layout(&self, connected: bool) {
        #[cfg(feature = "screenshot")]
        {
            let gs = self.shared.borrow();
            if connected {
                gs.drop_layout();
            } else {
                gs.drop_iframe_layout();
            }
        }
        #[cfg(not(feature = "screenshot"))]
        let _ = connected;
    }

    fn invalidate_attr_layout(&self, nid: i32, name: &str, value: Option<&str>, ns: Option<&str>) {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, (), |gs, dom, id| match value {
                Some(val) => {
                    super::dom::set_attr_layout_triage_ref(
                        gs,
                        dom,
                        id,
                        name,
                        val,
                        ns.unwrap_or(""),
                    );
                }
                None => {
                    super::dom::remove_attr_layout_triage_ref(gs, dom, id, name, ns.is_some());
                }
            });
        }
        #[cfg(not(feature = "screenshot"))]
        let _ = (nid, name, value, ns);
    }

    fn csp_meta(&self, add: Option<&str>) -> bool {
        let gs = self.shared.borrow();
        let mut csp = gs.csp.borrow_mut();
        if let Some(content) = add {
            csp.add_meta_content(content);
        }
        !csp.is_empty()
    }

    fn has_header_csp(&self) -> bool {
        self.shared.borrow().csp.borrow().has_header_policy()
    }

    fn set_viewport(&self, w: f32, h: f32) {
        self.shared.borrow().dom_core.bump_mutation_epoch();
        super::dom::set_viewport_shared(&self.shared, w, h);
    }

    fn set_media_env(&self, features: Vec<(String, String)>, is_print: bool) {
        self.shared.borrow().dom_core.bump_mutation_epoch();
        super::dom::set_media_env_shared(&self.shared, features, is_print);
    }

    fn add_css_transition(
        &self,
        nid: i32,
        prop: &str,
        from: &str,
        to: &str,
        duration_ms: f64,
        delay_ms: f64,
        easing: &str,
    ) {
        super::dom::add_css_transition_shared(
            &self.shared,
            nid,
            prop,
            from,
            to,
            duration_ms,
            delay_ms,
            easing,
        );
    }

    fn font_validate(&self, id: u64, payload: &str) -> bool {
        super::fonts::font_validate_impl(&self.shared.borrow(), id, payload)
    }

    fn font_sync(&self, doc_nid: u32, faces: Vec<diting_webidl::layout_host::DomSyncedFontFace>) {
        super::fonts::font_sync_impl(&self.shared.borrow(), doc_nid, faces);
    }

    fn font_css_rules(&self, doc_nid: u32, base_url_hint: &str) -> Vec<DomFontCssRule> {
        self.with_dom_or(Vec::new(), |gs, dom| {
            super::fonts::collect_css_font_face_rules_typed(gs, dom, doc_nid, base_url_hint)
        })
    }

    fn font_used_families(&self, doc_nid: u32, base_url_hint: &str) -> Vec<String> {
        self.with_dom_or(Vec::new(), |gs, dom| {
            super::fonts::collect_used_font_families(gs, dom, doc_nid, base_url_hint)
        })
    }

    fn css_demand_resources(&self, doc_nid: u32) -> Vec<(String, bool, bool)> {
        self.with_dom_or(Vec::new(), |gs, dom| {
            super::fonts::collect_css_demand_resources(gs, dom, doc_nid)
        })
    }

    fn paint_order(&self) -> Vec<i32> {
        #[cfg(feature = "screenshot")]
        {
            self.with_dom_or(Vec::new(), super::dom_style::paint_order_vals)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            Vec::new()
        }
    }

    fn event_offset(&self, nid: i32, px: f32, py: f32) -> Option<[f64; 2]> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::dom_style::event_offset_vals(gs, dom, id, px, py)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, px, py);
            None
        }
    }

    fn inner_text_style(&self, nid: i32) -> Option<DomInnerTextStyle> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, super::dom_style_snap::inner_text_style_typed)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = nid;
            None
        }
    }

    fn is_viewport_fixed(&self, nid: i32) -> bool {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, false, super::dom_style::is_viewport_fixed_val)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = nid;
            false
        }
    }

    fn is_scroll_container(&self, nid: i32, iframe_vp: &str) -> bool {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, false, |gs, dom, id| {
                super::dom_style::is_scroll_container_val(gs, dom, id, iframe_vp)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, iframe_vp);
            false
        }
    }

    fn fallback_box_geom(&self, nid: i32, need_offset_top: bool) -> DomFallbackBoxGeom {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, DomFallbackBoxGeom::default(), |gs, dom, id| {
                if need_offset_top {
                    let s = super::mock_box::mock_offset_top(gs, dom, id);
                    let offset_top = s
                        .trim()
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .map(f64::round);
                    return DomFallbackBoxGeom {
                        offset_top,
                        ..Default::default()
                    };
                }
                let raw = super::mock_box::mock_box_width_hint(gs, dom, id);
                if raw == "null" || raw.is_empty() {
                    return DomFallbackBoxGeom::default();
                }
                let raw_s = raw.as_str();
                let (base, float_align) = if let Some((b, rest)) = raw_s.rsplit_once(":fl") {
                    let off = rest
                        .strip_prefix('+')
                        .and_then(|n| n.parse::<f64>().ok())
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .unwrap_or(0.0);
                    (b, DomFallbackFloat::Left(off))
                } else if let Some((b, rest)) = raw_s.rsplit_once(":fr") {
                    let off = rest
                        .strip_prefix('+')
                        .and_then(|n| n.parse::<f64>().ok())
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .unwrap_or(0.0);
                    (b, DomFallbackFloat::Right(off))
                } else {
                    (raw_s, DomFallbackFloat::None)
                };
                let width = match base {
                    "shrink" => DomFallbackWidth::Shrink,
                    "block" => DomFallbackWidth::Block,
                    "null" => DomFallbackWidth::Unknown,
                    num => match num.parse::<f64>() {
                        Ok(px) if px >= 0.0 && px.is_finite() => DomFallbackWidth::Explicit(px),
                        _ => DomFallbackWidth::Unknown,
                    },
                };
                DomFallbackBoxGeom {
                    width,
                    float_align,
                    offset_top: None,
                }
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, need_offset_top);
            DomFallbackBoxGeom::default()
        }
    }

    fn iframe_host_geom(&self, nid: i32, parent_vp: &str) -> Option<[f64; 15]> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::dom_style::iframe_host_geom_vals(gs, dom, id, parent_vp)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, parent_vp);
            None
        }
    }

    fn scrollbar_hit(&self, nid: i32, x: f32, y: f32, ivp: &str) -> Option<(u8, f64)> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                if !gs.layout_policy.uses_real_layout() {
                    return None;
                }
                super::scrollbar_items::scrollbar_hit(gs, dom, id, x, y, ivp)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, x, y, ivp);
            None
        }
    }

    fn text_elem_rects(
        &self,
        is_text: bool,
        nid: i32,
        from: u32,
        to: u32,
    ) -> Option<Vec<[f64; 4]>> {
        self.with_nid_or(nid, None, |gs, dom, id| {
            super::text_geom::run_typed(gs, dom, is_text, id, from, to)
        })
    }

    fn computed_style_prop(&self, nid: i32, arg2: &str) -> String {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, String::new(), |gs, dom, id| {
                super::dom_style_snap::computed_style_prop_str(gs, dom, id, arg2)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, arg2);
            String::new()
        }
    }

    fn computed_style_transition_snap(
        &self,
        nid: i32,
        iframe_vp: Option<(f32, f32, bool)>,
        need_snap: bool,
        require_duration: bool,
    ) -> Option<TransitionStyleSnap> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::dom_style_snap::trans_snap::computed_style_transition_snap_impl(
                    gs,
                    dom,
                    id,
                    iframe_vp,
                    need_snap,
                    require_duration,
                )
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, iframe_vp, need_snap, require_duration);
            None
        }
    }

    fn computed_style_entries(&self, nid: i32, arg2: &str) -> Option<Vec<(String, String)>> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::dom_style_snap::computed_style_snapshot_entries(gs, dom, id, arg2)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, arg2);
            None
        }
    }

    fn io_style_props(&self, nid: i32) -> Option<DomIoStyleProps> {
        #[cfg(feature = "screenshot")]
        {
            if nid < 0 {
                return None;
            }
            let gs = self.shared.borrow();
            let dom = gs.dom.as_ref()?;
            let id = NodeId::new(nid as u32);
            // Fall back to JS getComputedStyle for detached/iframe nodes.
            if !dom.is_connected(id) {
                return None;
            }
            let mut epoch = dom.main_doc_layout_epoch();
            let layout_fresh = gs
                .layout_cache
                .borrow()
                .as_ref()
                .is_some_and(|(e, _)| *e == epoch)
                && !gs.layout_burst_borrowed.get();
            if !layout_fresh {
                epoch = super::layout_run::ensure_styles_needed(&gs, dom, epoch, Some(id));
            }
            let extract = |s: &diting_css::ComputedStyle| -> DomIoStyleProps {
                let get = |prop: &str| {
                    super::cssom_value::computed_style_value(s, prop, None, None)
                        .unwrap_or_default()
                };
                DomIoStyleProps {
                    transform: get("transform"),
                    position: get("position"),
                    overflow_x: get("overflow-x"),
                    overflow_y: get("overflow-y"),
                    clip_path: get("clip-path"),
                    overflow_clip_margin: get("overflow-clip-margin"),
                }
            };
            if let Some(res) = gs.layout_cache.borrow().as_ref().and_then(|(e, run)| {
                (*e == epoch)
                    .then(|| run.2.get(&id).map(|s| extract(s)))
                    .flatten()
            }) {
                return Some(res);
            }

            gs.style_cache.borrow().as_ref().and_then(|(e, styles)| {
                (*e == epoch)
                    .then(|| styles.get(&id).map(|s| extract(s)))
                    .flatten()
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = nid;
            None
        }
    }

    fn layout_rect(&self, nid: i32, iframe_vp: Option<(f32, f32, bool)>) -> Option<[f64; 4]> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| match iframe_vp {
                Some((w, h, no_scroll)) => {
                    if let Some(ans) = super::layout_run::svg_geom::svg_iframe_layout_rect(
                        gs, dom, id, w, h, no_scroll,
                    ) {
                        return ans;
                    }
                    super::dom_style::iframe_layout_rect_vals(gs, dom, id, w, h, no_scroll)
                }
                None => {
                    if let Some(ans) =
                        super::layout_run::svg_geom::svg_main_layout_rect(gs, dom, id)
                    {
                        return ans;
                    }
                    super::dom_style::layout_rect_vals(gs, dom, id).map(|[x, y, w, h]| {
                        [f64::from(x), f64::from(y), f64::from(w), f64::from(h)]
                    })
                }
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, iframe_vp);
            None
        }
    }

    fn client_offset_geom(&self, nid: i32, arg2: &str) -> Option<[f64; 6]> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::dom_style::client_offset_geom_vals(gs, dom, Some(id), arg2)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, arg2);
            None
        }
    }

    fn viewport_bars(&self, nid: i32, arg2: &str) -> Option<[f64; 6]> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::dom_style::viewport_bars_vals(gs, dom, Some(id), arg2)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, arg2);
            None
        }
    }

    fn scroll_extent(&self, nid: i32, arg2: &str) -> Option<[f64; 2]> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::dom_style::scroll_extent_vals(gs, dom, Some(id), arg2)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, arg2);
            None
        }
    }

    fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
        #[cfg(feature = "screenshot")]
        {
            self.with_dom_or(None, super::dom_style::implicit_root_viewport_vals)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            None
        }
    }

    fn css_zoom(&self, nid: i32) -> f64 {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, 1.0, super::dom_style_snap::css_zoom_val)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = nid;
            1.0
        }
    }

    fn css_zoom_in(&self, nid: i32, iframe_vp: Option<(f32, f32, bool)>) -> f64 {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, 1.0, |gs, dom, id| {
                super::scrollbar_items::css_zoom_in_val(gs, dom, id, iframe_vp)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, iframe_vp);
            1.0
        }
    }

    fn is_inline_display(&self, nid: i32, iframe_vp: Option<(f32, f32, bool)>) -> Option<bool> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::scrollbar_items::is_inline_display_val(gs, dom, id, iframe_vp)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, iframe_vp);
            None
        }
    }

    fn is_display_none_in(&self, nid: i32, iframe_vp: Option<(f32, f32, bool)>) -> Option<bool> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::scrollbar_items::is_display_none_in_val(gs, dom, id, iframe_vp)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, iframe_vp);
            None
        }
    }

    fn has_display_none_chain_in(
        &self,
        nid: i32,
        iframe_vp: Option<(f32, f32, bool)>,
    ) -> Option<bool> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::scrollbar_items::has_display_none_chain_in_val(gs, dom, id, iframe_vp)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, iframe_vp);
            None
        }
    }

    fn fast_elem_box_size(&self, nid: i32, mode: u8) -> Option<f64> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::scrollbar_items::fast_elem_box_size_val(gs, dom, id, mode)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, mode);
            None
        }
    }

    fn observer_geom_stamp(&self) -> String {
        let gs = self.shared.borrow();
        super::dom_style::observer_geom_stamp(&gs)
    }

    fn anim_candidate_selectors(&self) -> Option<(String, String)> {
        #[cfg(feature = "screenshot")]
        {
            let gs = self.shared.borrow();
            let dom = gs.dom.as_ref()?;
            super::anim_selectors::extract_anim_candidate_selectors(&gs, dom)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            None
        }
    }

    fn set_live_css_time(&self, t: Option<f64>) -> bool {
        #[cfg(feature = "screenshot")]
        {
            let valid = t.filter(|v| v.is_finite() && *v >= 0.0);
            let gs = self.shared.borrow();
            if gs.live_css_time.get() != valid {
                gs.live_css_time.set(valid);
                super::scrollbar_items::on_live_css_time_changed(&gs);
                return true;
            }
            false
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = t;
            false
        }
    }

    fn set_anim_custom_overrides(
        &self,
        overrides: diting_webidl::layout_host::AnimCustomOverrides,
    ) -> bool {
        #[cfg(feature = "screenshot")]
        {
            let next: Option<std::sync::Arc<diting_layout::AnimCustomOverrides>> = if overrides
                .is_empty()
            {
                None
            } else {
                let mut map = diting_layout::AnimCustomOverrides::with_capacity(overrides.len());
                for (nid, vals) in overrides {
                    if nid >= 0 && !vals.is_empty() {
                        map.insert(diting_dom::NodeId::new(nid as u32), vals);
                    }
                }
                (!map.is_empty()).then(|| std::sync::Arc::new(map))
            };
            let gs = self.shared.borrow();
            let prev_ov = {
                let mut cur = gs.anim_custom_overrides.borrow_mut();
                if *cur == next {
                    None
                } else {
                    Some(std::mem::replace(&mut *cur, next.clone()))
                }
            };
            if let Some(prev) = prev_ov {
                super::scrollbar_items::on_anim_custom_overrides_changed(&gs, &prev, &next);
                true
            } else {
                false
            }
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = overrides;
            false
        }
    }

    fn document_base_url(&self) -> String {
        let gs = self.shared.borrow();
        match &gs.dom {
            Some(dom) => super::dom::document_base_url_impl(&gs, dom),
            None => gs.document.url(),
        }
    }

    fn document_write(
        &self,
        html: Option<&str>,
    ) -> Vec<diting_webidl::layout_host::WritePlacement> {
        let Some(html) = html else {
            let gs = self.shared.borrow();
            #[cfg(feature = "screenshot")]
            gs.drop_layout();
            gs.pending_write_nav.set(true);
            *gs.write_stream.borrow_mut() = None;
            gs.dom_core.bump_mutation_epoch();
            return Vec::new();
        };
        self.with_dom_or(Vec::new(), |gs, dom| {
            gs.pending_write_nav.set(true);
            let mut slot = gs.write_stream.borrow_mut();
            let stream = slot.get_or_insert_with(crate::write_stream::DocumentWriteStream::new);
            stream
                .write(html, dom)
                .into_iter()
                .map(|p| diting_webidl::layout_host::WritePlacement {
                    parent: p.parent.map_or(0, |id| id.raw() as i32),
                    node: p.node.raw() as i32,
                    flags: p.flags,
                    script_text: p.script_text,
                })
                .collect()
        })
    }

    // --- Typed CSS custom & registered properties ---
    fn dom_custom_prop_for(&self, nid: i32, arg2: &str, name: &str) -> String {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, String::new(), |gs, dom, id| {
                super::dom_style::dom_custom_prop_for_impl(gs, dom, id, arg2, name)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, arg2, name);
            String::new()
        }
    }

    fn dom_custom_props_all_for(&self, nid: i32, arg2: &str) -> Vec<(String, String)> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, Vec::new(), |gs, dom, id| {
                super::dom_style::dom_custom_props_all_for_impl(gs, dom, id, arg2)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, arg2);
            Vec::new()
        }
    }

    fn registered_prop_query(&self, name: Option<&str>) -> RegisteredPropReply {
        let gs = self.shared.borrow();
        match name {
            Some(n) => {
                RegisteredPropReply::Info(super::dom_style::registered_prop_info_impl(&gs, n))
            }
            None => {
                RegisteredPropReply::Entries(super::dom_style::registered_prop_entries_impl(&gs))
            }
        }
    }

    fn local_geom(&self, nid: i32, iframe_vp: Option<(f32, f32, bool)>) -> Option<[f64; 10]> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| match iframe_vp {
                Some((w, h, no_scroll)) => {
                    if let Some(ans) = super::layout_run::svg_geom::svg_iframe_local_geom(
                        gs, dom, id, w, h, no_scroll,
                    ) {
                        return ans;
                    }
                    super::dom_style::iframe_local_geom_vals(gs, dom, id, w, h, no_scroll)
                }
                None => {
                    if let Some(ans) = super::layout_run::svg_geom::svg_main_local_geom(gs, dom, id)
                    {
                        return ans;
                    }
                    super::dom_style::local_geom_vals(gs, dom, id)
                }
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, iframe_vp);
            None
        }
    }

    fn inner_text(&self, nid: i32) -> Option<String> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, super::inner_text::inner_text_native)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = nid;
            None
        }
    }

    fn purge_dead_canvas_nodes(&self, nids: Option<&std::collections::HashSet<u32>>) {
        #[cfg(feature = "screenshot")]
        {
            let Ok(gs) = self.shared.try_borrow() else {
                return;
            };
            let Ok(mut map) = gs.canvas_images.try_borrow_mut() else {
                return;
            };
            if map.is_empty() {
                return;
            }
            if let Some(dead) = nids {
                if !dead.is_empty() {
                    map.retain(|cnid, _| !dead.contains(&cnid.raw()));
                }
            } else if let Some(dom) = gs.dom.as_ref() {
                map.retain(|&cnid, _| dom.with_node(cnid, |_| ()).is_some());
            }
        }
        #[cfg(not(feature = "screenshot"))]
        let _ = nids;
    }

    fn release_allocator_memory(&self) {
        crate::invoke_thread_release_hook();
    }

    fn cached_iframe_viewport(&self, nid: i32) -> Option<IframeVpLookup> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                Some(super::layout_run::iframe_run::lookup_iframe_viewport(
                    gs, dom, id,
                ))
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = nid;
            None
        }
    }

    fn store_iframe_viewport(&self, root_nid: i32, w: f32, h: f32, no_scroll: bool) {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(root_nid, (), |gs, dom, root| {
                super::layout_run::iframe_run::store_iframe_viewport(
                    gs, dom, root, w, h, no_scroll,
                );
            });
        }
        #[cfg(not(feature = "screenshot"))]
        let _ = (root_nid, w, h, no_scroll);
    }

    fn compute_intersection_batch(&self, req: &IoBatchRequest<'_>) -> Vec<IoBatchTargetResult> {
        #[cfg(feature = "screenshot")]
        {
            self.with_dom_or(Vec::new(), |gs, dom| {
                super::layout_run::incremental::compute_intersection_batch_impl(gs, dom, req)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = req;
            Vec::new()
        }
    }

    fn io_v2_doc_rects(
        &self,
        doc_root_nid: Option<i32>,
        iframe_vp: Option<(f32, f32, bool)>,
    ) -> Option<Vec<(i32, [f64; 4])>> {
        #[cfg(feature = "screenshot")]
        {
            self.with_dom_or(None, |gs, dom| {
                io_v2_doc_rects_impl(gs, dom, doc_root_nid, iframe_vp)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (doc_root_nid, iframe_vp);
            None
        }
    }

    fn offset_parent_nid(
        &self,
        nid: i32,
        iframe_vp: Option<(f32, f32, bool)>,
    ) -> Option<Option<i32>> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                offset_parent_nid_impl(gs, dom, id, iframe_vp)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, iframe_vp);
            None
        }
    }

    fn scroll_into_view_plan(
        &self,
        nid: i32,
        iframe_vp: Option<(f32, f32, bool)>,
    ) -> Option<ScrollIntoViewPlan> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, |gs, dom, id| {
                scroll_into_view_plan_impl(gs, dom, id, iframe_vp)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, iframe_vp);
            None
        }
    }

    fn hit_test_point(
        &self,
        doc_root_nid: i32,
        iframe_vp: Option<(f32, f32, bool)>,
        x: f32,
        y: f32,
        plural: bool,
    ) -> Option<HitTestPointResult> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(doc_root_nid, None, |gs, dom, root| {
                super::scrollbar_items::hit_test_doc_point_impl(
                    gs, dom, root, iframe_vp, x, y, plural,
                )
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (doc_root_nid, iframe_vp, x, y, plural);
            None
        }
    }

    fn purge_iframe_layout_caches(&self, old_root_nid: i32) {
        #[cfg(feature = "screenshot")]
        {
            if old_root_nid < 0 {
                return;
            }
            let Ok(gs) = self.shared.try_borrow() else {
                return;
            };
            super::layout_run::iframe_run::purge_iframe_caches(
                &gs,
                NodeId::new(old_root_nid as u32),
            );
        }
        #[cfg(not(feature = "screenshot"))]
        let _ = old_root_nid;
    }

    fn flush_dirty_iframe_layout(&self, iframe_el_nid: i32, iframe_root_nid: i32) {
        #[cfg(feature = "screenshot")]
        {
            if iframe_el_nid < 0 || iframe_root_nid < 0 {
                return;
            }
            let Ok(gs) = self.shared.try_borrow() else {
                return;
            };
            if !gs.layout_policy.uses_real_layout() {
                return;
            }
            let Some(dom) = gs.dom.as_ref() else {
                return;
            };
            let iframe_el_id = NodeId::new(iframe_el_nid as u32);
            let root = NodeId::new(iframe_root_nid as u32);
            if root == dom.document()
                || !dom.is_connected(iframe_el_id)
                || !dom.is_subdoc_root(root)
            {
                return;
            }
            let (vw, vh, no_scroll) =
                match super::layout_run::iframe_run::lookup_iframe_viewport(&gs, dom, root) {
                    IframeVpLookup::CachedIframe {
                        w, h, no_scroll, ..
                    } => (w, h, no_scroll),
                    IframeVpLookup::UncachedSubtree { .. } => {
                        let Some(g) =
                            super::dom_style::iframe_host_geom_vals(&gs, dom, iframe_el_id, "")
                        else {
                            return;
                        };
                        let (cw, ch) = (g[2], g[3]);
                        if !cw.is_finite() || !ch.is_finite() || cw <= 0.0 || ch <= 0.0 {
                            return;
                        }
                        let (vw, vh) = (cw.round() as f32, ch.round() as f32);
                        if vw <= 0.0 || vh <= 0.0 {
                            return;
                        }
                        let no_scroll = dom
                            .with_node(iframe_el_id, |n| {
                                n.get_attribute("scrolling").is_some_and(|s| {
                                    let t = s.trim();
                                    t.eq_ignore_ascii_case("no")
                                        || t.eq_ignore_ascii_case("noscroll")
                                        || t.eq_ignore_ascii_case("off")
                                })
                            })
                            .unwrap_or(false);
                        super::layout_run::iframe_run::store_iframe_viewport(
                            &gs, dom, root, vw, vh, no_scroll,
                        );
                        (vw, vh, no_scroll)
                    }
                    IframeVpLookup::MainDoc => return,
                };
            if vw <= 0.0 || vh <= 0.0 {
                return;
            }
            if super::layout_run::has_warm_iframe_layout_shared(&gs, dom, root, vw, vh, no_scroll) {
                return;
            }
            let _ = super::layout_run::with_iframe_layout_shared(
                &gs,
                dom,
                root,
                vw,
                vh,
                no_scroll,
                |_, _| (),
            );
        }
        #[cfg(not(feature = "screenshot"))]
        let _ = (iframe_el_nid, iframe_root_nid);
    }
}

#[cfg(feature = "screenshot")]
fn io_v2_doc_rects_impl(
    gs: &super::JsState,
    dom: &diting_dom::DomTree,
    doc_root_nid: Option<i32>,
    iframe_vp: Option<(f32, f32, bool)>,
) -> Option<Vec<(i32, [f64; 4])>> {
    use super::dom_style::root_html_node;
    use super::hit_test::sticky_shifts;
    use super::layout_run::incremental::{
        clean_f32_coord, iframe_node_viewport_rect, main_node_viewport_rect,
    };
    use super::layout_run::{ensure_layout_run, iframe_layout_run_opts, with_iframe_layout_shared};

    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    if let (Some(root_raw), Some((vw, vh, no_scroll))) = (doc_root_nid, iframe_vp) {
        if root_raw < 0 {
            return None;
        }
        let root = NodeId::new(root_raw as u32);
        if root == dom.document() {
            return None;
        }
        let scrolls = dom.scroll_offsets();
        if let Some(out) =
            with_iframe_layout_shared(gs, dom, root, vw, vh, no_scroll, |out, styles| {
                let html_root = root_html_node(dom, root, &styles);
                let mut res = Vec::with_capacity(out.rects.len());
                for &id in out.rects.keys() {
                    let r = iframe_node_viewport_rect(
                        dom, &out.rects, &styles, root, html_root, &scrolls, id,
                    );
                    res.push((id.raw() as i32, r));
                }
                res
            })
        {
            return Some(out);
        }
        let run = iframe_layout_run_opts(gs, dom, root, vw, vh, no_scroll);
        let html_root = root_html_node(dom, root, &run.2);
        let mut out = Vec::with_capacity(run.0.len());
        for &id in run.0.keys() {
            let r = iframe_node_viewport_rect(dom, &*run.0, &run.2, root, html_root, &scrolls, id);
            out.push((id.raw() as i32, r));
        }
        return Some(out);
    }
    let epoch = ensure_layout_run(gs, dom, dom.main_doc_layout_epoch());
    let shifts = sticky_shifts(gs, dom);
    let root_scroll = (
        clean_f32_coord(f64::from(gs.scroll_offset.0)),
        clean_f32_coord(f64::from(gs.scroll_offset.1)),
    );
    let guard = gs.layout_cache.borrow();
    let (_, run) = guard.as_ref().filter(|(e, _)| *e == epoch)?;
    let mut out = Vec::with_capacity(run.0.len());
    for &id in run.0.keys() {
        let r = main_node_viewport_rect(dom, &run.0, &run.2, &shifts, root_scroll, id);
        out.push((id.raw() as i32, r));
    }
    Some(out)
}

#[cfg(feature = "screenshot")]
fn compute_offset_parent_from_styles<S: super::dom_style::StyleMapView + ?Sized>(
    dom: &diting_dom::DomTree,
    styles: &S,
    doc_root: NodeId,
    nid: NodeId,
) -> Option<Option<i32>> {
    use super::dom_style::{has_display_none_direct, root_html_node};
    use super::layout_run::incremental::{
        doc_body_node, establishes_fixed_cb, flat_elem_parent_within,
    };
    use diting_css::PositionMode;

    let html_root = root_html_node(dom, doc_root, styles);
    if Some(nid) == html_root {
        return Some(None);
    }
    let is_self_body = dom
        .with_node(nid, |n| {
            n.as_element()
                .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("body"))
        })
        .unwrap_or(false);
    if is_self_body {
        return Some(None);
    }
    if has_display_none_direct(dom, styles, doc_root, nid)? {
        return Some(None);
    }
    let el_st = styles.get_style(&nid)?;
    let el_is_fixed = el_st.position == Some(PositionMode::Fixed);
    let el_is_static = matches!(el_st.position, None | Some(PositionMode::Static));
    let body_node = doc_body_node(dom, html_root);

    let mut cur = flat_elem_parent_within(dom, nid, doc_root);
    for _ in 0..512 {
        let Some(anc) = cur else {
            break;
        };
        let ast = styles.get_style(&anc)?;
        if !ast.display_contents {
            if el_is_fixed {
                if establishes_fixed_cb(ast, true) {
                    return Some(Some(anc.raw() as i32));
                }
            } else {
                if Some(anc) == body_node {
                    return Some(Some(anc.raw() as i32));
                }
                if !matches!(ast.position, None | Some(PositionMode::Static)) {
                    return Some(Some(anc.raw() as i32));
                }
                if establishes_fixed_cb(ast, true) {
                    return Some(Some(anc.raw() as i32));
                }
                if el_is_static {
                    let is_table_cell_or_table = dom
                        .with_node(anc, |n| {
                            n.as_element().is_some_and(|e| {
                                e.local.as_str().eq_ignore_ascii_case("td")
                                    || e.local.as_str().eq_ignore_ascii_case("th")
                                    || e.local.as_str().eq_ignore_ascii_case("table")
                            })
                        })
                        .unwrap_or(false);
                    if is_table_cell_or_table {
                        return Some(Some(anc.raw() as i32));
                    }
                }
            }
        }
        cur = flat_elem_parent_within(dom, anc, doc_root);
    }
    Some(None)
}

#[cfg(feature = "screenshot")]
fn offset_parent_nid_impl(
    gs: &super::JsState,
    dom: &diting_dom::DomTree,
    nid: NodeId,
    iframe_vp: Option<(f32, f32, bool)>,
) -> Option<Option<i32>> {
    use super::layout_run::incremental::subtree_doc_root;
    use super::layout_run::{
        cached_iframe_layout_run, ensure_styles_needed, iframe_styles_only,
        with_iframe_styles_shared,
    };

    if let Some((vw, vh, no_scroll)) = iframe_vp {
        if vw <= 0.0 || vh <= 0.0 {
            return None;
        }
        let root = subtree_doc_root(dom, nid);
        if root == dom.document() {
            return None;
        }
        if let Some(res) = with_iframe_styles_shared(gs, dom, root, vw, vh, no_scroll, |styles| {
            compute_offset_parent_from_styles(dom, &styles, root, nid)
        }) {
            return res;
        }
        if let Some(run) = cached_iframe_layout_run(gs, dom, root, vw, vh, no_scroll) {
            return compute_offset_parent_from_styles(dom, &run.2, root, nid);
        }
        let styles = iframe_styles_only(gs, dom, root, vw, vh);
        return compute_offset_parent_from_styles(dom, &*styles, root, nid);
    }
    if !dom.is_connected(nid) {
        return Some(None);
    }
    let epoch = ensure_styles_needed(gs, dom, dom.main_doc_layout_epoch(), Some(nid));
    if gs.layout_policy.uses_real_layout() {
        let guard = gs.layout_cache.borrow();
        if let Some((e, run)) = guard.as_ref()
            && *e == epoch
        {
            return compute_offset_parent_from_styles(dom, &run.2, dom.document(), nid);
        }
    }
    let guard = gs.style_cache.borrow();
    let (_, styles) = guard.as_ref().filter(|(e, _)| *e == epoch)?;
    compute_offset_parent_from_styles(dom, styles, dom.document(), nid)
}

#[cfg(test)]
mod tests {
    use crate::runtime::JsRuntime;

    #[test]
    fn js_dom_host_stylesheet_epoch_distinguishes_trees_and_ext_sheets() {
        let mut rt = JsRuntime::new();
        let read_ep = |rt: &mut JsRuntime| {
            rt.runtime
                .with_scope(|scope| diting_webidl::document::stylesheet_epoch(scope))
                .unwrap_or(0)
        };
        assert_eq!(read_ep(&mut rt), 0);

        let dom1 = diting_dom::parse_html("<html><body><div id='a'></div></body></html>");
        rt.set_dom(dom1);
        let ep1 = read_ep(&mut rt);
        assert_ne!(ep1, 0);

        // Adding an external stylesheet entry bumps stylesheet_epoch.
        rt.with_state(|st| {
            st.ext_sheets.borrow_mut().insert(
                "https://example.com/a.css".to_string(),
                ".a{color:red}".to_string(),
            );
        });
        let ep_ext = read_ep(&mut rt);
        assert_ne!(ep_ext, ep1);

        // Replacing the DomTree with a fresh tree yields a distinct stylesheet_epoch.
        let dom2 =
            diting_dom::parse_html("<html><body><div style='color:blue'>hi</div></body></html>");
        assert!(dom2.has_inline_style());
        rt.set_dom(dom2);
        let ep2 = read_ep(&mut rt);
        assert_ne!(ep2, ep1);
        assert_ne!(ep2, ep_ext);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn anim_sweep_skips_dom_scans_on_normal_mutations_and_handles_dynamic_sheets() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            "<html><head><style>.plain { color: red; }</style></head><body><div id='root'></div></body></html>",
        ));
        rt.set_url("http://example.com/anim-cache");

        // 1. Warm the candidate selector once, then spy on document.querySelector /
        //    document.querySelectorAll across 30 separate microtask mutations: ZERO
        //    style/link/[style] scans should occur.
        let script = r#"
        async () => {
            const root = document.getElementById('root');
            const seed = document.createElement('div');
            root.appendChild(seed);
            await Promise.resolve();
            await new Promise(r => setTimeout(r, 10));

            let qsStyleCalls = 0;
            let qsaStyleCalls = 0;
            const origQs = document.querySelector.bind(document);
            const origQsa = document.querySelectorAll.bind(document);
            document.querySelector = function(sel) {
                if (String(sel).includes('style')) qsStyleCalls++;
                return origQs(sel);
            };
            document.querySelectorAll = function(sel) {
                if (String(sel).includes('style')) qsaStyleCalls++;
                return origQsa(sel);
            };

            for (let i = 0; i < 30; i++) {
                const el = document.createElement('div');
                el.className = 'item-' + i;
                el.textContent = 'row ' + i;
                root.appendChild(el);
                await Promise.resolve();
            }
            await new Promise(r => setTimeout(r, 15));

            // Restoring original query methods before dynamic stylesheet checks.
            document.querySelector = origQs;
            document.querySelectorAll = origQsa;
            return { qsStyleCalls, qsaStyleCalls };
        }"#;
        let res = rt
            .call_function_on_remote(script, None, &[], true, true)
            .await
            .unwrap();
        assert_eq!(
            res.value.unwrap(),
            serde_json::json!({ "qsStyleCalls": 0, "qsaStyleCalls": 0 }),
            "normal DOM mutations must trigger ZERO stylesheet / [style] scans"
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test(flavor = "current_thread")]
    async fn anim_sweep_reacts_to_dynamic_style_text_cssom_adopted_inline_and_removal() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            "<html><head></head><body></body></html>",
        ));
        rt.set_url("http://example.com/anim-dynamic");

        let script = r#"
        async () => {
            const wait = (ms) => new Promise(r => setTimeout(r, ms));
            const starts = [];
            const cancels = [];
            const trans = [];
            document.body.addEventListener('animationstart', (e) => starts.push(e.animationName));
            document.body.addEventListener('animationcancel', (e) => cancels.push(e.animationName));
            document.body.addEventListener('transitionend', (e) => trans.push(e.propertyName));

            // 1. Start with NO stylesheets and NO inline styles: gate is false.
            const plain = document.createElement('div');
            plain.className = 'dyn1';
            document.body.appendChild(plain);
            await wait(25);

            // 2. Dynamically insert <style>: gate flips false -> true and .dyn1 starts!
            const st = document.createElement('style');
            st.textContent = '@keyframes k1{from{opacity:0}to{opacity:1}} .dyn1{animation:k1 30ms linear}';
            document.head.appendChild(st);
            await wait(60);

            // 3. Edit style.textContent in place to define a new animation class.
            st.textContent = '@keyframes k2{from{opacity:0}to{opacity:1}} .dyn2{animation:k2 30ms linear}';
            const el2 = document.createElement('div');
            el2.className = 'dyn2';
            document.body.appendChild(el2);
            await wait(60);

            // 3b. Edit style.firstChild.data in place (same text node mutated via characterData).
            st.firstChild.data = '@keyframes k2b{from{opacity:0}to{opacity:1}} .dyn2b{animation:k2b 30ms linear}';
            const el2b = document.createElement('div');
            el2b.className = 'dyn2b';
            document.body.appendChild(el2b);
            await wait(60);

            // 4. style.appendChild(Text) adds a new rule.
            st.appendChild(document.createTextNode(' @keyframes k3{from{opacity:0}to{opacity:1}} .dyn3{animation:k3 30ms linear}'));
            const el3 = document.createElement('div');
            el3.className = 'dyn3';
            document.body.appendChild(el3);
            await wait(60);

            // 5. CSSOM sheet.insertRule + sheet.deleteRule.
            const idx = st.sheet.insertRule('.dyn4{animation:k3 30ms linear}', st.sheet.cssRules.length);
            const el4 = document.createElement('div');
            el4.className = 'dyn4';
            document.body.appendChild(el4);
            await wait(60);
            st.sheet.deleteRule(idx);
            const el4b = document.createElement('div');
            el4b.className = 'dyn4';
            document.body.appendChild(el4b);
            await wait(40);

            // 6. Remove <style> while a long animation is active -> cancels it!
            st.textContent = '@keyframes klong{from{opacity:0}to{opacity:1}} .klong{animation:klong 500ms linear}';
            const elLong = document.createElement('div');
            elLong.className = 'klong';
            document.body.appendChild(elLong);
            await wait(30);
            st.remove();
            // Trigger a microtask sweep after removing the last stylesheet.
            const nudge = document.createElement('span');
            document.body.appendChild(nudge);
            await wait(40);

            // 7. document.adoptedStyleSheets = [sheetA], swap to pre-built [sheetB] (same rule count!), then [].
            const adoptedA = new CSSStyleSheet();
            adoptedA.replaceSync('@keyframes kadA{from{opacity:0}to{opacity:1}} .kadA{animation:kadA 30ms linear}');
            const adoptedB = new CSSStyleSheet();
            adoptedB.replaceSync('@keyframes kadB{from{opacity:0}to{opacity:1}} .kadB{animation:kadB 30ms linear}');
            document.adoptedStyleSheets = [adoptedA];
            const elAdA = document.createElement('div');
            elAdA.className = 'kadA';
            document.body.appendChild(elAdA);
            await wait(60);
            document.adoptedStyleSheets = [adoptedB];
            const elAdB = document.createElement('div');
            elAdB.className = 'kadB';
            document.body.appendChild(elAdB);
            await wait(60);
            document.adoptedStyleSheets = [];
            const elAd2 = document.createElement('div');
            elAd2.className = 'kadB';
            document.body.appendChild(elAd2);
            await wait(40);

            // 8. Inline el.style.animation and el.style.transition on a document with no stylesheets.
            const elInline = document.createElement('div');
            document.body.appendChild(elInline);
            await wait(20);
            elInline.style.animation = 'kinline 30ms linear';
            elInline.style.transition = 'opacity 40ms linear';
            elInline.style.opacity = '1';
            await wait(20);
            elInline.style.opacity = '0';
            await wait(100);

            return { starts, cancels, trans };
        }"#;
        let res = rt
            .call_function_on_remote(script, None, &[], true, true)
            .await
            .unwrap();
        let v = res.value.unwrap();
        assert_eq!(
            v["starts"],
            serde_json::json!([
                "k1", "k2", "k2b", "k3", "k3", "klong", "kadA", "kadB", "kinline"
            ]),
            "all dynamic stylesheet, characterData, CSSOM, adoptedStyleSheets swap, and inline animation starts must fire: {v}"
        );
        assert_eq!(
            v["cancels"],
            serde_json::json!(["klong"]),
            "removing all stylesheets must cancel active animations: {v}"
        );
        assert_eq!(
            v["trans"],
            serde_json::json!(["opacity"]),
            "inline el.style.transition must fire transitionend without stylesheets: {v}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wave5a_native_nodelist_and_bulk_fragment_contracts() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            "<!doctype html><html><body><div id='root'></div><label for='i1'>L</label><input id='i1' name='n1'></body></html>",
        ));
        rt.set_url("https://example.com/");
        let script = r#"
        async () => {
            'use strict';
            const root = document.getElementById('root');
            const nl = root.childNodes;
            const sameIdentity = (root.childNodes === nl);
            const isInst = nl instanceof NodeList;
            const tagStr = Object.prototype.toString.call(nl);

            // Empty NodeList checks
            const emptyLen = nl.length;
            const emptyIn0 = 0 in nl;
            const emptyKeys = Object.keys(nl);

            // Bulk append 200 divs (including one with id for named-access delta)
            const frag = document.createDocumentFragment();
            for (let i = 0; i < 200; i++) {
                const d = document.createElement('div');
                d.className = 'c' + i;
                d.setAttribute('data-i', String(i));
                d.textContent = 't' + i;
                if (i === 5) d.id = 'bulkHit5';
                frag.appendChild(d);
            }
            const retFrag = root.appendChild(frag);
            const fragEmptyAfter = frag.childNodes.length === 0;
            const lenAfter = nl.length;
            const namedHit = document.getElementById('bulkHit5') === nl[5] && window.bulkHit5 === nl[5];

            // Indexed access, item(), in, Object.keys, GOPD, iterators
            const item0Match = nl.item(0) === nl[0] && nl[0].textContent === 't0';
            const itemOob = nl.item(999) === null && nl[999] === undefined;
            const in0 = 0 in nl;
            const in200 = 200 in nl;
            const keysLen = Object.keys(nl).length;
            const d0 = Object.getOwnPropertyDescriptor(nl, '0');
            const d0Ok = d0 && d0.value === nl[0] && d0.writable === false && d0.enumerable === true && d0.configurable === true;
            const dOob = Object.getOwnPropertyDescriptor(nl, '999') === undefined;
            let forOfCount = 0;
            for (const x of nl) { if (x.nodeType === 1) forOfCount++; }
            let forEachCount = 0;
            nl.forEach((x, idx) => { if (x === nl[idx]) forEachCount++; });
            const keysIter = [...nl.keys()].length;
            const valsIter = [...nl.values()].length;
            const entsIter = [...nl.entries()][1][0] === 1 && [...nl.entries()][1][1] === nl[1];

            // Strict mode mutation rejections + Reflect false returns
            let setThrew = false;
            try { nl[0] = document.createElement('span'); } catch (e) { setThrew = e instanceof TypeError; }
            let defThrew = false;
            try { Object.defineProperty(nl, '0', { value: 1 }); } catch (e) { defThrew = e instanceof TypeError; }
            let delThrew = false;
            try { delete nl[0]; } catch (e) { delThrew = e instanceof TypeError; }
            const reflSet = Reflect.set(nl, 0, 1);
            const reflDef = Reflect.defineProperty(nl, 0, { value: 1 });
            const reflDel = Reflect.deleteProperty(nl, 0);

            // Live labels & getElementsByName NodeLists
            const i1 = document.getElementById('i1');
            const labelsOk = i1.labels instanceof NodeList && i1.labels.length === 1 && i1.labels[0].tagName === 'LABEL';
            const byName = document.getElementsByName('n1');
            const byNameOk = byName instanceof NodeList && byName.length === 1 && byName[0] === i1;

            // Tag/nodeType fast paths across HTML, prefixed HTML NS, SVG, Text, Comment, XML doc
            const div0 = nl[0];
            const prefHtml = document.createElementNS('http://www.w3.org/1999/xhtml', 'x:div');
            const svgEl = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
            const txt = document.createTextNode('hi');
            const cmt = document.createComment('c');
            const xmlDoc = document.implementation.createDocument(null, 'root', null);
            const xmlDiv = xmlDoc.createElementNS('http://www.w3.org/1999/xhtml', 'div');
            const tagsOk = div0.tagName === 'DIV' && div0.nodeName === 'DIV' && div0.localName === 'div' && div0.nodeType === 1
                && prefHtml.tagName === 'X:DIV' && prefHtml.localName === 'div'
                && svgEl.tagName === 'svg' && svgEl.nodeType === 1
                && txt.nodeType === 3 && txt.nodeName === '#text'
                && cmt.nodeType === 8 && cmt.nodeName === '#comment'
                && xmlDiv.tagName === 'div' && xmlDiv.localName === 'div';

            // MutationObserver bail-out on fragment bulk insert
            const moAdded = [];
            const mo = new MutationObserver(recs => {
                for (const r of recs) moAdded.push(r.addedNodes.length);
            });
            mo.observe(root, { childList: true });
            const f2 = document.createDocumentFragment();
            f2.appendChild(document.createElement('span'));
            f2.appendChild(document.createElement('p'));
            root.appendChild(f2);
            await Promise.resolve();
            mo.disconnect();

            // Script bail-out on fragment bulk insert
            window.__fragScriptRan = 0;
            const f3 = document.createDocumentFragment();
            const sc = document.createElement('script');
            sc.textContent = 'window.__fragScriptRan = 42;';
            f3.appendChild(sc);
            root.appendChild(f3);

            // Hierarchy cycle check on fragment bulk insert
            let cycleThrew = false;
            try {
                const f4 = document.createDocumentFragment();
                const outer = document.createElement('div');
                const inner = document.createElement('div');
                outer.appendChild(inner);
                f4.appendChild(outer);
                inner.appendChild(f4);
            } catch (e) {
                cycleThrew = e.name === 'HierarchyRequestError';
            }

            // Text nodeValue setter still works through nodelevel fast path
            txt.nodeValue = 'updated';
            div0.nodeValue = 'ignored';

            return {
                sameIdentity, isInst, tagStr, emptyLen, emptyIn0, emptyKeysLen: emptyKeys.length,
                retFragEq: retFrag === frag, fragEmptyAfter, lenAfter, namedHit,
                item0Match, itemOob, in0, in200, keysLen, d0Ok, dOob,
                forOfCount, forEachCount, keysIter, valsIter, entsIter,
                setThrew, defThrew, delThrew, reflSet, reflDef, reflDel,
                labelsOk, byNameOk, tagsOk, moAdded,
                fragScriptRan: window.__fragScriptRan, cycleThrew,
                txtVal: txt.nodeValue, div0Val: div0.nodeValue,
            };
        }"#;
        let res = rt
            .call_function_on_remote(script, None, &[], true, true)
            .await
            .unwrap();
        let v = res.value.unwrap();
        assert_eq!(v["sameIdentity"], true, "{v}");
        assert_eq!(v["isInst"], true, "{v}");
        assert_eq!(v["tagStr"], "[object NodeList]", "{v}");
        assert_eq!(v["emptyLen"], 0, "{v}");
        assert_eq!(v["emptyIn0"], false, "{v}");
        assert_eq!(v["emptyKeysLen"], 0, "{v}");
        assert_eq!(v["retFragEq"], true, "{v}");
        assert_eq!(v["fragEmptyAfter"], true, "{v}");
        assert_eq!(v["lenAfter"], 200, "{v}");
        assert_eq!(v["namedHit"], true, "{v}");
        assert_eq!(v["item0Match"], true, "{v}");
        assert_eq!(v["itemOob"], true, "{v}");
        assert_eq!(v["in0"], true, "{v}");
        assert_eq!(v["in200"], false, "{v}");
        assert_eq!(v["keysLen"], 200, "{v}");
        assert_eq!(v["d0Ok"], true, "{v}");
        assert_eq!(v["dOob"], true, "{v}");
        assert_eq!(v["forOfCount"], 200, "{v}");
        assert_eq!(v["forEachCount"], 200, "{v}");
        assert_eq!(v["keysIter"], 200, "{v}");
        assert_eq!(v["valsIter"], 200, "{v}");
        assert_eq!(v["entsIter"], true, "{v}");
        assert_eq!(v["setThrew"], true, "{v}");
        assert_eq!(v["defThrew"], true, "{v}");
        assert_eq!(v["delThrew"], true, "{v}");
        assert_eq!(v["reflSet"], false, "{v}");
        assert_eq!(v["reflDef"], false, "{v}");
        assert_eq!(v["reflDel"], false, "{v}");
        assert_eq!(v["labelsOk"], true, "{v}");
        assert_eq!(v["byNameOk"], true, "{v}");
        assert_eq!(v["tagsOk"], true, "{v}");
        assert_eq!(v["moAdded"], serde_json::json!([2]), "{v}");
        assert_eq!(v["fragScriptRan"], 42, "{v}");
        assert_eq!(v["cycleThrew"], true, "{v}");
        assert_eq!(v["txtVal"], "updated", "{v}");
        assert_eq!(v["div0Val"], serde_json::Value::Null, "{v}");
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore]
    async fn wave5a_dom_hotpath_microbench() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            "<!doctype html><html><body><div id='root'></div></body></html>",
        ));
        rt.set_url("https://example.com/");
        let script = r#"
        () => {
            function bench(rounds, fn) {
                const samples = [];
                for (let r = 0; r < rounds; r++) {
                    const t0 = performance.now();
                    fn();
                    samples.push(performance.now() - t0);
                }
                samples.sort((a, b) => a - b);
                return Number(samples[Math.floor(samples.length / 2)].toFixed(3));
            }
            const root = document.getElementById('root');
            const N = 1500;
            let divs = [];
            let frag;

            // Warmup
            for (let w = 0; w < 2; w++) {
                root.textContent = '';
                frag = document.createDocumentFragment();
                for (let i = 0; i < 200; i++) {
                    const d = document.createElement('div');
                    d.className = 'card';
                    d.setAttribute('data-id', String(i));
                    d.textContent = 'item ' + i;
                    frag.appendChild(d);
                }
                root.appendChild(frag);
            }

            const createElement_1500 = bench(7, () => {
                divs = new Array(N);
                for (let i = 0; i < N; i++) divs[i] = document.createElement('div');
            });
            const className_1500 = bench(7, () => {
                for (let i = 0; i < N; i++) divs[i].className = 'card item-' + i;
            });
            const setAttribute_1500 = bench(7, () => {
                for (let i = 0; i < N; i++) divs[i].setAttribute('data-id', String(i));
            });
            const textContent_1500 = bench(7, () => {
                for (let i = 0; i < N; i++) divs[i].textContent = 'item ' + i;
            });
            const frag_append_samples = [];
            for (let r = 0; r < 7; r++) {
                const ds = new Array(N);
                for (let i = 0; i < N; i++) {
                    const d = document.createElement('div');
                    d.textContent = 'item ' + i;
                    ds[i] = d;
                }
                const f = document.createDocumentFragment();
                const t0 = performance.now();
                for (let i = 0; i < N; i++) f.appendChild(ds[i]);
                frag_append_samples.push(performance.now() - t0);
            }
            frag_append_samples.sort((a, b) => a - b);
            const frag_append_1500 = Number(frag_append_samples[3].toFixed(3));
            const root_appendFrag = bench(7, () => {
                root.textContent = '';
                frag = document.createDocumentFragment();
                for (let i = 0; i < N; i++) {
                    const d = document.createElement('div');
                    frag.appendChild(d);
                }
                const t0 = performance.now();
                root.appendChild(frag);
                return performance.now() - t0;
            });
            // Measure root_appendFrag net directly:
            const root_appendFrag_samples = [];
            for (let r = 0; r < 7; r++) {
                root.textContent = '';
                const f = document.createDocumentFragment();
                for (let i = 0; i < N; i++) {
                    const d = document.createElement('div');
                    d.className = 'card';
                    d.textContent = 'item ' + i;
                    f.appendChild(d);
                }
                const t0 = performance.now();
                root.appendChild(f);
                root_appendFrag_samples.push(performance.now() - t0);
            }
            root_appendFrag_samples.sort((a, b) => a - b);
            const root_appendFrag_net = Number(root_appendFrag_samples[3].toFixed(3));

            // Fresh nodes for first-access childNodes_len_1500 + warm childNodes_len_1500
            const cn_first_samples = [];
            for (let r = 0; r < 7; r++) {
                const ds = new Array(N);
                for (let i = 0; i < N; i++) {
                    const d = document.createElement('div');
                    d.textContent = 'x';
                    ds[i] = d;
                }
                let s = 0;
                const t0 = performance.now();
                for (let i = 0; i < N; i++) s += ds[i].childNodes.length;
                cn_first_samples.push(performance.now() - t0);
                if (s !== N) throw new Error('bad s');
            }
            cn_first_samples.sort((a, b) => a - b);
            const childNodes_len_1500 = Number(cn_first_samples[3].toFixed(3));

            const kids = [];
            for (let c = root.firstChild; c; c = c.nextSibling) kids.push(c);
            const nextSibling_7500 = bench(7, () => {
                let n = 0;
                for (let k = 0; k < 5; k++) {
                    for (let c = root.firstChild; c; c = c.nextSibling) n++;
                }
                if (n !== 7500) throw new Error('bad ns ' + n);
            });
            const nodeType_7500 = bench(7, () => {
                let s = 0;
                for (let k = 0; k < 5; k++) {
                    for (let i = 0; i < N; i++) s += kids[i].nodeType;
                }
                if (s !== 7500) throw new Error('bad nt');
            });
            const tagName_7500 = bench(7, () => {
                let s = 0;
                for (let k = 0; k < 5; k++) {
                    for (let i = 0; i < N; i++) s += kids[i].tagName.length;
                }
                if (s !== 22500) throw new Error('bad tn');
            });
            return {
                childNodes_len_1500,
                root_appendFrag_net,
                frag_append_1500,
                className_1500,
                textContent_1500,
                setAttribute_1500,
                createElement_1500,
                nextSibling_7500,
                nodeType_7500,
                tagName_7500,
            };
        }"#;
        let res = rt
            .call_function_on_remote(script, None, &[], true, false)
            .await
            .unwrap();
        println!("WAVE5A_BENCH={}", res.value.unwrap());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wave6a_fast_api_and_hotpath_edge_cases() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            "<!doctype html><html><body><div id='root'></div></body></html>",
        ));
        rt.set_url("https://example.com/");
        let script = r#"
        async () => {
            'use strict';
            const root = document.getElementById('root');
            const el = document.createElement('div');
            root.appendChild(el);

            // Warm V8 TurboFan / Maglev Fast API ICs on all 7 fast bindings.
            function warmLoop(n) {
                let acc = 0;
                const nl = el.childNodes;
                for (let i = 0; i < n; i++) {
                    el.className = 'c-' + i;
                    el.setAttribute('data-k', 'v-' + i);
                    el.textContent = 't-' + i;
                    acc += el.nodeType;
                    acc += el.isConnected ? 1 : 0;
                    acc += el.hasAttribute('data-k') ? 1 : 0;
                    acc += nl.length;
                }
                return acc;
            }
            const warmAcc = warmLoop(4000);
            if (warmAcc !== 4000 * 4) throw new Error('warmAcc=' + warmAcc);

            // 1) setAttribute arity & non-string / UTF-8 / >256B values after JIT warmup
            let oneArgThrew = false;
            try { el.setAttribute('only-name'); } catch (e) { oneArgThrew = e instanceof TypeError; }
            if (!oneArgThrew) throw new Error('setAttribute 1-arg must throw TypeError');

            el.setAttribute('data-u', undefined);
            el.setAttribute('data-n', null);
            el.setAttribute('data-num', 42);
            const utf8Val = 'héllo-🌍-中文';
            const longVal = 'x'.repeat(400);
            el.setAttribute('data-utf8', utf8Val);
            el.setAttribute('data-long', longVal);
            if (el.getAttribute('data-u') !== 'undefined') throw new Error('attr undef');
            if (el.getAttribute('data-n') !== 'null') throw new Error('attr null');
            if (el.getAttribute('data-num') !== '42') throw new Error('attr num');
            if (el.getAttribute('data-utf8') !== utf8Val) throw new Error('attr utf8');
            if (el.getAttribute('data-long') !== longVal) throw new Error('attr long');
            if (!el.hasAttribute('data-utf8') || el.hasAttribute('data-missing')) {
                throw new Error('hasAttribute mismatch');
            }

            // 2) className edge cases (UTF-8, >256B, null/undefined/number/empty)
            el.className = utf8Val;
            if (el.className !== utf8Val) throw new Error('className utf8');
            el.className = longVal;
            if (el.className !== longVal) throw new Error('className long');
            el.className = null;
            if (el.className !== 'null') throw new Error('className null');
            el.className = '';
            if (el.className !== '') throw new Error('className empty');

            // 3) textContent edge cases + live Text wrapper preservation (must NOT mutate live wrapper)
            el.textContent = 'before';
            const liveText = el.firstChild;
            el.textContent = 'after';
            if (liveText.nodeValue !== 'before') throw new Error('live text mutated in place!');
            if (el.textContent !== 'after') throw new Error('textContent after');
            el.textContent = utf8Val;
            if (el.textContent !== utf8Val) throw new Error('textContent utf8');
            el.textContent = longVal;
            if (el.textContent !== longVal) throw new Error('textContent long');
            el.textContent = null;
            if (el.textContent !== '' || el.childNodes.length !== 0) throw new Error('textContent null');
            el.textContent = undefined;
            if (el.textContent !== '' || el.childNodes.length !== 0) throw new Error('textContent undef');

            // 4) MutationObserver must still see className, setAttribute, and textContent mutations
            const recs = [];
            const mo = new MutationObserver(list => {
                for (const r of list) recs.push(r.type + ':' + (r.attributeName || '') + ':' + (r.oldValue || ''));
            });
            el.className = 'old-c';
            el.textContent = 'old-t';
            mo.observe(el, { attributes: true, attributeOldValue: true, childList: true });
            el.className = 'new-c';
            el.setAttribute('data-mo', '1');
            el.textContent = 'new-t';
            await Promise.resolve();
            mo.disconnect();
            if (recs.length < 3 || !recs.some(r => r === 'attributes:class:old-c')
                || !recs.some(r => r.startsWith('attributes:data-mo:'))
                || !recs.some(r => r.startsWith('childList:'))) {
                throw new Error('MO missed fast mutation: ' + JSON.stringify(recs));
            }

            // 5) Non-DOM / wrong-internal-field / Proxy receivers on Fast API getters & methods
            //    (must never crash or misread non-DOM internal fields as packed DOM pointers).
            const ntGet = Object.getOwnPropertyDescriptor(Node.prototype, 'nodeType').get;
            const icGet = Object.getOwnPropertyDescriptor(Node.prototype, 'isConnected').get;
            const cnSet = Object.getOwnPropertyDescriptor(Element.prototype, 'className').set;
            const tcSet = Object.getOwnPropertyDescriptor(Node.prototype, 'textContent').set;
            const nlLenGet = Object.getOwnPropertyDescriptor(NodeList.prototype, 'length').get;
            const badReceivers = [
                {},
                Object.create(Node.prototype),
                Object.create(Element.prototype),
                Object.create(NodeList.prototype),
                new URL('https://example.com/'),
            ];
            for (const bad of badReceivers) {
                if (ntGet.call(bad) !== 0) throw new Error('bad nodeType');
                if (icGet.call(bad) !== false) throw new Error('bad isConnected');
                try { cnSet.call(bad, 'x'); } catch (_) {}
                try { tcSet.call(bad, 'x'); } catch (_) {}
                try { Element.prototype.setAttribute.call(bad, 'a', 'b'); } catch (_) {}
                try { Element.prototype.hasAttribute.call(bad, 'a'); } catch (_) {}
                let nlThrew = false;
                try { nlLenGet.call(bad); } catch (e) { nlThrew = e instanceof TypeError; }
                if (!nlThrew) throw new Error('NodeList.length on invalid receiver must throw TypeError');
            }
            // User Proxy does NOT forward internal slots (WebIDL) and must not crash;
            // platform Proxy (HTMLFormElement) MUST unwrap cleanly across all fast paths.
            const px = new Proxy(el, {});
            if (ntGet.call(px) !== 0 || icGet.call(px) !== false) {
                throw new Error('user Proxy unexpectedly bypassed internal slot check');
            }
            const form = document.createElement('form');
            root.appendChild(form);
            form.className = 'fc';
            form.setAttribute('data-f', '1');
            form.textContent = 'ft';
            if (form.nodeType !== 1 || form.isConnected !== true
                || !form.hasAttribute('data-f') || form.className !== 'fc'
                || form.textContent !== 'ft' || form.childNodes.length !== 1) {
                throw new Error('platform Proxy (form) failed');
            }
            const detached = document.createElement('span');
            if (detached.nodeType !== 1 || detached.isConnected !== false) {
                throw new Error('detached span check failed');
            }
            const txt = document.createTextNode('hi');
            const cmt = document.createComment('c');
            const frag = document.createDocumentFragment();
            if (txt.nodeType !== 3 || cmt.nodeType !== 8 || frag.nodeType !== 11 || document.nodeType !== 9) {
                throw new Error('leaf nodeType check failed');
            }

            // 6) O(1) child_count & childNodes.length accuracy across mutations
            const box = document.createElement('div');
            const bnl = box.childNodes;
            if (box.childNodes !== bnl || bnl.length !== 0) throw new Error('box empty');
            const a = document.createElement('p');
            const b = document.createElement('span');
            const c = document.createElement('em');
            box.appendChild(a);
            box.appendChild(b);
            box.insertBefore(c, b);
            if (bnl.length !== 3 || box.firstChild !== a || a.nextSibling !== c || c.nextSibling !== b) {
                throw new Error('box insertBefore');
            }
            box.removeChild(c);
            if (bnl.length !== 2) throw new Error('box removeChild');
            box.textContent = '';
            if (bnl.length !== 0) throw new Error('box clear');

            // 7) window.document fast getter identity
            if (window.document !== document) throw new Error('window.document mismatch');

            return 'OK';
        }"#;
        let res = rt
            .call_function_on_remote(script, None, &[], true, true)
            .await
            .unwrap();
        assert_eq!(res.value.unwrap(), serde_json::json!("OK"));
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test(flavor = "current_thread")]
    async fn track_d_batch_io_scroll_offset_hit_and_iframe_purge() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            r#"<!doctype html><html><head><style>
                body { margin: 0; }
                #rel { position: relative; width: 200px; height: 200px; }
                #child { position: absolute; top: 10px; left: 20px; width: 50px; height: 30px; }
                #hidden { display: none; }
                #scroller { overflow: auto; width: 100px; height: 60px; }
                #spacer { height: 200px; }
                #target { width: 40px; height: 20px; }
                #hit { position: fixed; top: 10px; left: 10px; width: 40px; height: 40px; }
                iframe { width: 320px; height: 240px; border: 0; }
            </style></head><body>
                <div id="rel"><div id="child"></div></div>
                <div id="hidden"><div id="hiddenChild"></div></div>
                <div id="scroller"><div id="spacer"></div><div id="target"></div></div>
                <div id="hit"></div>
                <iframe id="f"></iframe>
            </body></html>"#,
        ));
        rt.set_url("http://example.com/track-d");
        let script = r#"
        async () => {
            // 1) Pure-Rust offsetParent (main doc + display:none)
            const rel = document.getElementById('rel');
            const child = document.getElementById('child');
            const hiddenChild = document.getElementById('hiddenChild');
            if (child.offsetParent !== rel) throw new Error('offsetParent mismatch');
            if (hiddenChild.offsetParent !== null) throw new Error('hidden offsetParent must be null');
            if (document.body.offsetParent !== null) throw new Error('body offsetParent must be null');

            // 2) Cascade-free elementFromPoint (main doc)
            const hit = document.getElementById('hit');
            if (document.elementFromPoint(20, 20) !== hit) throw new Error('elementFromPoint main mismatch');

            // 3) Pure-Rust scrollIntoView (both zero-scroll early exit and scrollable ancestor)
            const scroller = document.getElementById('scroller');
            const target = document.getElementById('target');
            child.scrollIntoView({ block: 'nearest', inline: 'nearest' });
            target.scrollIntoView({ block: 'start', inline: 'nearest' });
            if (scroller.scrollTop <= 0) throw new Error('scroller did not scroll: ' + scroller.scrollTop);

            // 4) Iframe: cached viewport, offsetParent, elementFromPoint, and Rust-batch IntersectionObserver
            const f = document.getElementById('f');
            const fdoc = f.contentDocument;
            fdoc.body.style.margin = '0';
            fdoc.body.innerHTML = '<div id="ir" style="position:relative;width:120px;height:120px"><a id="ia" style="display:block;width:80px;height:40px">link</a></div><div id="ioff" style="margin-top:900px;width:40px;height:40px">far</div>';
            const ir = fdoc.getElementById('ir');
            const ia = fdoc.getElementById('ia');
            const ioff = fdoc.getElementById('ioff');
            if (ia.offsetParent !== ir) throw new Error('iframe offsetParent mismatch');
            const r1 = ia.getBoundingClientRect();
            const r2 = ia.getBoundingClientRect();
            if (r1.width !== 80 || r2.height !== 40) throw new Error('iframe gBCR mismatch: ' + r1.width + 'x' + r2.height);
            if (fdoc.elementFromPoint(10, 10) !== ia) throw new Error('iframe elementFromPoint mismatch');

            const entries = await new Promise((resolve) => {
                const seen = [];
                const io = new IntersectionObserver((list) => {
                    seen.push(...list);
                    if (seen.length >= 2) {
                        io.disconnect();
                        resolve(seen);
                    }
                });
                io.observe(ia);
                io.observe(ioff);
            });
            const eA = entries.find(e => e.target === ia);
            const eOff = entries.find(e => e.target === ioff);
            if (!eA || !eA.isIntersecting || eA.intersectionRatio < 0.99) {
                throw new Error('iframe IO visible target wrong: ' + (eA && eA.intersectionRatio));
            }
            if (!eOff || eOff.isIntersecting) {
                throw new Error('iframe IO offscreen target wrong');
            }
            return 'OK';
        }"#;
        let res = rt
            .call_function_on_remote(script, None, &[], true, true)
            .await
            .unwrap();
        assert_eq!(res.value.unwrap(), serde_json::json!("OK"));

        // Verify iframe viewport cache was populated, then synchronously purged on iframe detach.
        let had_vp_before = rt.with_state(|st| !st.iframe_vp_cache.borrow().is_empty());
        assert!(
            had_vp_before,
            "iframe_vp_cache must warm on 1-level iframe geometry reads"
        );

        rt.evaluate("document.getElementById('f').remove()")
            .unwrap();
        let (vp_after, layout_after) = rt.with_state(|st| {
            (
                st.iframe_vp_cache.borrow().is_empty(),
                st.iframe_layout_cache.borrow().is_none(),
            )
        });
        assert!(
            vp_after,
            "iframe detach must synchronously purge iframe_vp_cache"
        );
        assert!(
            layout_after,
            "iframe detach must synchronously purge iframe_layout_cache"
        );
    }

    #[cfg(feature = "screenshot")]
    #[test]
    fn svg_descendant_gbcr_avoids_paint_upgrade_and_scroll_snap_is_iframe_scoped() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            r#"<!DOCTYPE html><html><body style="margin:0">
                <svg id="m-svg" viewBox="0 0 100 50" style="display:block;width:200px;height:100px">
                    <rect id="m-rect" x="10" y="5" width="20" height="10" />
                    <path id="m-path" d="M 0 0 L 40 0 L 40 25 Z" />
                </svg>
                <iframe id="f" style="width:400px;height:300px;border:0"></iframe>
            </body></html>"#,
        ));
        rt.set_url("http://example.com/svg-test");
        // Inject an unrelated external sheet containing `scroll-margin` into
        // `gs.ext_sheets` to verify iframe `scroll_into_view_plan` does not
        // suffer false positives from unrelated sheets.
        rt.with_state(|st| {
            st.ext_sheets.borrow_mut().insert(
                "http://other.example/unrelated.css".to_string(),
                ".x { scroll-margin-top: 24px; }".to_string(),
            );
        });

        let main_r = rt
            .evaluate(
                r#"JSON.stringify((() => {
                    const r = document.getElementById('m-rect').getBoundingClientRect();
                    const p = document.getElementById('m-path').getBoundingClientRect();
                    return [r.x, r.y, r.width, r.height, p.width, p.height];
                })())"#,
            )
            .unwrap();
        assert_eq!(main_r, "[20,10,40,20,80,50]");
        let main_paint_ready = rt.with_state(|st| st.layout_paint_ready.get());
        assert!(
            !main_paint_ready,
            "main-doc SVG descendant gBCR must not upgrade full document to paint layout"
        );

        let iframe_res = rt
            .evaluate(
                r#"JSON.stringify((() => {
                    const f = document.getElementById('f');
                    const d = f.contentDocument;
                    d.body.style.margin = '0';
                    d.body.innerHTML = '<svg id="i-svg" viewBox="0 0 100 100" style="display:block;width:200px;height:200px"><g transform="translate(5, 10)"><rect id="i-r" x="10" y="5" width="25" height="15"/><path id="i-p" d="M 0 0 L 30 0 L 30 20 Z"/></g></svg><input id="inp" style="display:block;width:100px;height:20px" />';
                    const r1 = d.getElementById('i-r').getBoundingClientRect();
                    const p1 = d.getElementById('i-p').getBoundingClientRect();
                    d.getElementById('i-r').setAttribute('x', '20');
                    d.getElementById('i-p').setAttribute('d', 'M 0 0 L 50 0 L 50 40 Z');
                    const r2 = d.getElementById('i-r').getBoundingClientRect();
                    const p2 = d.getElementById('i-p').getBoundingClientRect();
                    return [r1.x, r1.y, r1.width, r1.height, p1.width, r2.x, p2.width, p2.height];
                })())"#,
            )
            .unwrap();
        assert_eq!(iframe_res, "[30,30,50,30,60,50,100,80]");
        let iframe_upgraded_paint = rt.with_state(|st| {
            st.iframe_layout_cache
                .borrow()
                .as_ref()
                .is_some_and(|(_, _, _, _, has_paint, _, _, _)| *has_paint)
        });
        assert!(
            !iframe_upgraded_paint,
            "iframe SVG descendant gBCR must not upgrade full iframe to paint layout"
        );

        // Verify `scroll_into_view_plan` inside iframe ignores unrelated `ext_sheets`
        // scroll-margin rules and detects real iframe `<style>` scroll-margin rules.
        let inp_nid = rt.with_state(|st| {
            let dom = st.dom.as_ref().unwrap();
            let view = dom.read_view();
            (0..view.node_slot_count())
                .find_map(|slot| {
                    let nid = dom.live_node_id_at_slot(slot)?;
                    view.get(nid)
                        .is_some_and(|n| n.get_attribute("id") == Some("inp"))
                        .then_some(nid)
                })
                .expect("iframe #inp node")
        });
        let has_snap_before = rt.with_state(|st| {
            let dom = st.dom.as_ref().unwrap();
            let plan =
                super::scroll_into_view_plan_impl(st, dom, inp_nid, Some((400.0, 300.0, false)))
                    .expect("iframe scroll_into_view_plan");
            plan.has_scroll_snap_box_css
        });
        assert!(
            !has_snap_before,
            "unrelated ext_sheets scroll-margin must not poison iframe scroll_into_view_plan"
        );

        rt.evaluate(
            r#"(() => {
                const d = document.getElementById('f').contentDocument;
                const st = d.createElement('style');
                st.textContent = '#inp { scroll-margin-top: 12px; }';
                d.head.appendChild(st);
            })()"#,
        )
        .unwrap();
        let has_snap_after = rt.with_state(|st| {
            let dom = st.dom.as_ref().unwrap();
            let plan =
                super::scroll_into_view_plan_impl(st, dom, inp_nid, Some((400.0, 300.0, false)))
                    .expect("iframe scroll_into_view_plan after style");
            plan.has_scroll_snap_box_css
        });
        assert!(
            has_snap_after,
            "iframe's own <style> scroll-margin must be detected by scroll_into_view_plan"
        );
    }

    #[cfg(feature = "screenshot")]
    #[test]
    fn iframe_box_geom_and_zoom_avoid_js_get_computed_style_and_stay_exact() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            r#"<!DOCTYPE html><html><body style="margin:0">
                <div id="m-box" style="box-sizing:border-box;width:120px;height:60px;border:5px solid #000"></div>
                <span id="m-inline">hi</span>
                <div id="m-zoom" style="zoom:2;width:50px;height:30px"></div>
                <div id="m-hide" style="display:none;width:80px;height:40px"></div>
                <iframe id="f" style="width:400px;height:300px;border:0"></iframe>
            </body></html>"#,
        ));
        rt.set_url("http://example.com/box-fast");

        let res = rt
            .evaluate(
                r#"JSON.stringify((() => {
                    const f = document.getElementById('f');
                    const d = f.contentDocument;
                    d.body.style.margin = '0';
                    d.head.innerHTML = '<style>.css-hide { display: none; }</style>';
                    d.body.innerHTML =
                        '<div id="ib" style="box-sizing:border-box;width:200px;height:90px;border:4px solid #000;display:flex;outline:none;font-size:14px"></div>' +
                        '<span id="ii">text</span>' +
                        '<div id="iz" style="zoom:2;width:60px;height:40px"></div>' +
                        '<div id="ih" style="display:none;width:100px;height:50px"></div>' +
                        '<div id="ip" class="css-hide"><div id="ic" style="zoom:2;width:50px;height:20px"></div></div>' +
                        '<svg id="isvg" viewBox="0 0 100 50" style="display:block;width:200px;height:100px"><rect id="irect" x="10" y="5" width="30" height="20"/></svg>';

                    // Warm iframe viewport cache with one read.
                    const ib = d.getElementById('ib');
                    const _warm = ib.offsetWidth;

                    let gcsCalls = 0;
                    const origGcs = window.getComputedStyle;
                    window.getComputedStyle = function(...args) {
                        gcsCalls++;
                        return origGcs.apply(this, args);
                    };

                    const mb = document.getElementById('m-box');
                    const mi = document.getElementById('m-inline');
                    const mz = document.getElementById('m-zoom');
                    const mh = document.getElementById('m-hide');
                    const ii = d.getElementById('ii');
                    const iz = d.getElementById('iz');
                    const ih = d.getElementById('ih');
                    const ic = d.getElementById('ic');
                    const irect = d.getElementById('irect');

                    const out = {
                        mBox: [mb.offsetWidth, mb.offsetHeight, mb.clientWidth, mb.clientHeight, mb.currentCSSZoom],
                        mInline: [mi.clientWidth, mi.clientHeight],
                        mZoom: [mz.offsetWidth, mz.offsetHeight, mz.clientWidth, mz.currentCSSZoom],
                        mHide: [mh.offsetWidth, mh.clientWidth],
                        iBox: [ib.offsetWidth, ib.offsetHeight, ib.clientWidth, ib.clientHeight, ib.currentCSSZoom],
                        iInline: [ii.clientWidth, ii.clientHeight],
                        iZoom: [iz.offsetWidth, iz.offsetHeight, iz.clientWidth, iz.currentCSSZoom],
                        iHide: [ih.offsetWidth, ih.clientWidth],
                        iChildHidden: [ic.offsetWidth, ic.clientWidth, ic.currentCSSZoom],
                        iSvgRectClient: [irect.clientLeft, irect.clientTop, irect.clientWidth, irect.clientHeight],
                        gcsCalls,
                    };
                    window.getComputedStyle = origGcs;
                    return out;
                })())"#,
            )
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(res.as_str().unwrap()).unwrap();
        assert_eq!(v["mBox"], serde_json::json!([120, 60, 110, 50, 1]));
        assert_eq!(v["mInline"], serde_json::json!([0, 0]));
        assert_eq!(v["mZoom"], serde_json::json!([50, 30, 50, 2]));
        assert_eq!(v["mHide"], serde_json::json!([0, 0]));
        assert_eq!(v["iBox"], serde_json::json!([200, 90, 192, 82, 1]));
        assert_eq!(v["iInline"], serde_json::json!([0, 0]));
        assert_eq!(v["iZoom"], serde_json::json!([60, 40, 60, 2]));
        assert_eq!(v["iHide"], serde_json::json!([0, 0]));
        assert_eq!(v["iChildHidden"], serde_json::json!([0, 0, 1]));
        assert_eq!(v["iSvgRectClient"], serde_json::json!([0, 0, 60, 40]));
        assert_eq!(
            v["gcsCalls"],
            serde_json::json!(0),
            "box geometry & currentCSSZoom fast paths must trigger ZERO JS getComputedStyle calls"
        );
        let (iframe_has_paint, iframe_mat_styles) = rt.with_state(|st| {
            st.iframe_layout_cache
                .borrow()
                .as_ref()
                .map(|(_, _, _, _, hp, _, run, _)| (*hp, run.2.len()))
                .unwrap_or((false, 0))
        });
        assert!(
            !iframe_has_paint && iframe_mat_styles == 0,
            "iframe box/SVG client geometry must never materialize HashMap<NodeId, ComputedStyle>"
        );
    }

    #[cfg(all(test, feature = "screenshot"))]
    #[tokio::test(flavor = "current_thread")]
    async fn wave22c_raf_flushes_dirty_visible_iframe_skips_warm_hidden_canvas() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            r#"<!doctype html><html><body style="margin:0"></body></html>"#,
        ));
        rt.set_url("http://example.com/raf-sync");

        // 1. Dynamically mount visible + display:none iframes (Speedometer 3
        //    pattern) WITHOUT calling .focus() or getBoundingClientRect(), then
        //    wait for one requestAnimationFrame.
        let setup_script = r#"
            async () => {
                const vis = document.createElement('iframe');
                vis.id = 'vis';
                vis.style.cssText = 'width:420px;height:300px;border:0';
                document.body.appendChild(vis);
                const hid = document.createElement('iframe');
                hid.id = 'hid';
                hid.style.cssText = 'display:none;width:420px;height:300px;border:0';
                document.body.appendChild(hid);
                const vdoc = vis.contentDocument;
                const hdoc = hid.contentDocument;
                vdoc.body.style.margin = '0';
                vdoc.body.innerHTML = '<div id="box" style="width:120px;height:40px">hi</div><canvas id="cv" width="60" height="40"></canvas>';
                hdoc.body.style.margin = '0';
                hdoc.body.innerHTML = '<div id="hbox" style="width:120px;height:40px">hidden</div>';
                await new Promise(r => requestAnimationFrame(r));
                return 'OK';
            }
        "#;
        let setup_res = rt
            .call_function_on_remote(setup_script, None, &[], true, true)
            .await
            .unwrap();
        assert_eq!(setup_res.value.unwrap(), serde_json::json!("OK"));

        let (vis_root, hid_root) = rt.with_state(|st| {
            let dom = st.dom.as_ref().unwrap();
            let view = dom.read_view();
            let find_root = |id_val: &str| {
                let nid = (0..view.node_slot_count())
                    .find_map(|slot| {
                        let id = dom.live_node_id_at_slot(slot)?;
                        view.get(id)
                            .is_some_and(|n| n.get_attribute("id") == Some(id_val))
                            .then_some(id)
                    })
                    .expect("iframe child node");
                super::super::layout_run::incremental::subtree_doc_root(dom, nid)
            };
            (find_root("box"), find_root("hbox"))
        });

        let (vis_gen_1, vis_warm_1, hid_has_slot, hid_has_vp) = rt.with_state(|st| {
            let dom = st.dom.as_ref().unwrap();
            let vis_warm = super::super::layout_run::has_warm_iframe_layout_shared(
                st, dom, vis_root, 420.0, 300.0, false,
            );
            let sessions = st.incremental_sessions.borrow();
            let vis_gen = sessions.iframe_slot(vis_root).map_or(0, |s| s.solve_gen);
            let hid_slot = sessions.iframe_slot(hid_root).is_some();
            let hid_vp = st.iframe_vp_cache.borrow().contains_key(&hid_root);
            (vis_gen, vis_warm, hid_slot, hid_vp)
        });
        assert!(
            vis_warm_1 && vis_gen_1 == 1,
            "end-of-rAF must warm dirty visible iframe once: warm={vis_warm_1} gen={vis_gen_1}"
        );
        assert!(
            !hid_has_slot && !hid_has_vp,
            "end-of-rAF must skip display:none hidden iframe: slot={hid_has_slot} vp={hid_has_vp}"
        );

        // 2. Clean rAF must hit O(1) warm skip (solve_gen unchanged).
        let _ = rt
            .call_function_on_remote(
                "async () => { await new Promise(r => requestAnimationFrame(r)); return 'OK'; }",
                None,
                &[],
                true,
                true,
            )
            .await
            .unwrap();
        let vis_gen_2 = rt.with_state(|st| {
            st.incremental_sessions
                .borrow()
                .iframe_slot(vis_root)
                .map_or(0, |s| s.solve_gen)
        });
        assert_eq!(
            vis_gen_2, vis_gen_1,
            "clean rAF must skip already-warm iframe in O(1)"
        );

        // 3. Canvas-only draw inside visible iframe followed by rAF must NOT trigger
        //    an extra iframe layout solve.
        let canvas_script = r#"
            async () => {
                const cv = document.getElementById('vis').contentDocument.getElementById('cv');
                const ctx = cv.getContext('2d');
                ctx.fillStyle = '#ff0000';
                ctx.fillRect(0, 0, 20, 20);
                await new Promise(r => requestAnimationFrame(r));
                return 'OK';
            }
        "#;
        let _ = rt
            .call_function_on_remote(canvas_script, None, &[], true, true)
            .await
            .unwrap();
        let vis_gen_3 = rt.with_state(|st| {
            st.incremental_sessions
                .borrow()
                .iframe_slot(vis_root)
                .map_or(0, |s| s.solve_gen)
        });
        assert_eq!(
            vis_gen_3, vis_gen_1,
            "canvas-only paint in iframe must NOT trigger extra rAF layout solve"
        );

        // 4. Mutating visible iframe DOM and waiting for rAF must flush incrementally.
        let mutate_script = r#"
            async () => {
                const vdoc = document.getElementById('vis').contentDocument;
                const extra = vdoc.createElement('div');
                extra.style.cssText = 'width:100px;height:25px';
                extra.textContent = 'added';
                vdoc.body.appendChild(extra);
                await new Promise(r => requestAnimationFrame(r));
                return 'OK';
            }
        "#;
        let _ = rt
            .call_function_on_remote(mutate_script, None, &[], true, true)
            .await
            .unwrap();
        let (vis_gen_4, vis_inc_4) = rt.with_state(|st| {
            let sessions = st.incremental_sessions.borrow();
            let slot = sessions.iframe_slot(vis_root).expect("vis slot");
            (slot.solve_gen, slot.session.last_used_incremental_solve())
        });
        assert_eq!(
            vis_gen_4,
            vis_gen_1 + 1,
            "dirty iframe DOM mutation must flush once at end of rAF"
        );
        assert!(
            vis_inc_4,
            "dirty iframe DOM flush on rAF must use incremental layout solve"
        );
    }
}
