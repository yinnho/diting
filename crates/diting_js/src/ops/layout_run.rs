// 布局执行族：整树 layout run + iframe 视口 + 吸附/滚动器分类 + 墨迹范围 — split out of the god file (ratchet, #75).

#[cfg(feature = "screenshot")]
use std::collections::{HashMap, HashSet};

#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};
#[cfg(feature = "screenshot")]
use url::Url;

#[cfg(feature = "screenshot")]
use super::JsState;

pub(super) mod iframe_run;
pub(super) mod incremental;
pub(super) mod session_slot;
pub(super) mod sheet_cache;
pub(super) mod svg_geom;

#[cfg(feature = "screenshot")]
pub(crate) use iframe_run::{
    cached_iframe_layout_run, clear_thread_iframe_geom_cache, has_warm_iframe_layout_shared,
    iframe_layout_run_for_node, iframe_layout_run_opts, iframe_layout_run_opts_with_ink,
    iframe_layout_run_paint, iframe_styles_only, parse_iframe_viewport_opts,
    with_iframe_layout_shared, with_iframe_styles_shared,
};
#[cfg(feature = "screenshot")]
pub(crate) fn clear_thread_sheet_piece_cache() {
    sheet_cache::clear_thread_piece_cache();
    iframe_run::clear_thread_iframe_caches();
}

/// Compact deterministic digest of the paint-stripped cascade (element count +
/// two independent 64-bit hashes over sorted `(NodeId, layout_fields)`), stored
/// beside `SolvedGeometry` in `JsState::geometry_cache` without cloning every
/// element's `ComputedStyle`.
#[cfg(feature = "screenshot")]
pub(super) type LayoutIdentity = (usize, u64, u64);

/// One style+layout run over the live tree (see [`JsState::layout_cache`]):
/// every element's border-box rect, the paint order, the cascaded
/// ComputedStyle per element, the flat paint-item list in paint order
/// (band paint's input — computed anyway, so caching it is free), and the
/// per-element LOCAL geometry pair (pre-map border box + total accumulated
/// map) backing the event-coordinate surface (`local_geom`/`event_offset`
/// ops, blitz #663 family).
#[cfg(feature = "screenshot")]
pub(crate) type LayoutRun = (
    std::rc::Rc<HashMap<NodeId, [f32; 4]>>,
    Vec<NodeId>,
    diting_layout::SharedStyleMap,
    Vec<diting_layout::PaintItem>,
    std::rc::Rc<HashMap<NodeId, ([f32; 4], [f32; 6])>>,
    // Sticky subtree item spans (root-scroller v1): (node, start, end) into
    // the items vec — see layout_collect. Readers pair them with the
    // scroll-dependent shift map (sticky_shifts).
    Vec<diting_layout::StickySpan>,
    // Scroller subtree item spans (sticky v2): same shape, one per real
    // scroll container, recorded after its Clip and closed before its
    // PopClip — the read-time shift walk translates the span when the
    // container's scrollTop/scrollLeft is non-zero.
    Vec<diting_layout::StickySpan>,
);

/// Document base for a `<link rel=stylesheet>` href. The first `<base href>`
/// in the tree, resolved against the document URL; otherwise the document
/// URL. Same rule as the commit-time sheet fetch.
#[cfg(feature = "screenshot")]
pub(super) fn sheet_base_url(dom: &DomTree, doc_url: &str) -> Option<Url> {
    let doc = Url::parse(doc_url).ok()?;
    if !dom.may_have_base() {
        return Some(doc);
    }
    let href = dom
        .query_selector_all("base")
        .ok()
        .into_iter()
        .flatten()
        .find_map(|nid| {
            dom.with_node(nid, |n| {
                n.get_attribute("href")
                    .map(|s| s.to_string())
                    .filter(|s| !s.is_empty())
            })
            .flatten()
        });
    match href {
        Some(href) => doc.join(&href).ok().or(Some(doc)),
        None => Some(doc),
    }
}

#[cfg(feature = "screenshot")]
pub(super) fn upgrade_solved_images(gs: &JsState, solved: &mut diting_layout::SolvedGeometry) {
    if solved.needs_paint_images() {
        let bytes_map = gs.image_bytes.borrow();
        let net = (!bytes_map.is_empty()).then_some(&*bytes_map);
        solved.upgrade_images_for_paint(&gs.image_decode_cache, net);
    }
}

#[cfg(feature = "screenshot")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LayoutMode {
    StyleOnly,
    GeometryOnly,
    WithPaint,
}

/// Temporarily leases the cached `ParsedSheets` out of `gs.sheet_parse_cache`
/// so shadow-DOM and `@container` cascades can append their small rule delta
/// in place onto `Vec<ParsedRule>` without deep-cloning all base rules (e.g.
/// 16k+ rules on heavy SPAs). Truncates back to `base_rules_len`, reverts any
/// shadow keyframe overrides, and restores `sheet_parse_cache` unconditionally
/// on drop.
#[cfg(feature = "screenshot")]
struct SheetRulesLease<'a> {
    gs: &'a JsState,
    key: u64,
    parsed: Option<super::state::ParsedSheets>,
    base_rules_len: usize,
    kf_undo: Vec<(String, Option<diting_css::Keyframes>)>,
}

#[cfg(feature = "screenshot")]
impl Drop for SheetRulesLease<'_> {
    fn drop(&mut self) {
        if let Some(mut parsed) = self.parsed.take() {
            if let Some(inner) = std::sync::Arc::get_mut(&mut parsed) {
                if inner.0.len() > self.base_rules_len {
                    inner.0.truncate(self.base_rules_len);
                    if inner.0.capacity() > self.base_rules_len.saturating_add(1024) {
                        inner.0.shrink_to(self.base_rules_len);
                    }
                }
                for (name, prev) in self.kf_undo.drain(..).rev() {
                    match prev {
                        Some(old) => {
                            inner.1.insert(name, old);
                        }
                        None => {
                            inner.1.remove(&name);
                        }
                    }
                }
            }
            *self.gs.sheet_parse_cache.borrow_mut() = Some((self.key, parsed));
        }
    }
}

/// Run the diting style + layout pipeline over the live DOM tree.
/// When `precomputed_styles` is provided (from a fresh same-epoch `style_cache`
/// hit), pass-1 style computation is skipped on non-shadow documents.
#[cfg(feature = "screenshot")]
pub(super) fn layout_run_all(
    gs: &JsState,
    dom: &DomTree,
    mode: LayoutMode,
    precomputed_styles: Option<diting_layout::SharedStyleMap>,
) -> (LayoutRun, (f32, f32)) {
    let solve = mode != LayoutMode::StyleOnly;
    let collect_paint = mode == LayoutMode::WithPaint;
    let trace = diting_env::env_knobs::parse_env_bool(
        std::env::var("DITING_LAYOUT_TRACE").ok().as_deref(),
        false,
    );
    let t0 = std::time::Instant::now();
    let (viewport_width, viewport_height) = gs.viewport;
    let mut env_sig_lazy: Option<String> = None;
    let (css_key, light_css_key, font_hint_key, css_bytes, shadow_groups, cache_hit, t_css, parsed) = {
        use std::hash::{Hash, Hasher};
        let ext = gs.ext_sheets.borrow();
        let ext_map: &HashMap<String, String> = &ext;
        let reg_props_snap = gs.registered_props.borrow().clone();
        let fast_key = sheet_cache::build_light_sheet_fast_key(gs, dom, ext_map, &reg_props_snap);
        let fast_hit_parsed = fast_key
            .as_ref()
            .and_then(sheet_cache::lookup_light_sheet_fast)
            .and_then(|fv| {
                let mut cache = gs.sheet_parse_cache.borrow_mut();
                if cache.as_ref().is_some_and(|(k, _)| *k == fv.light_css_key) {
                    cache.take().map(|(_, p)| (fv, p))
                } else {
                    None
                }
            });
        if let Some((fv, parsed)) = fast_hit_parsed {
            let t_css = t0.elapsed();
            diting_css::props::restore_snapshot(&parsed.3);
            diting_css::props::sync_js_entries(&reg_props_snap);
            (
                fv.css_key,
                fv.light_css_key,
                fv.font_hint_key,
                fv.css_bytes,
                Vec::new(),
                true,
                t_css,
                parsed,
            )
        } else {
            let env_sig = env_sig_lazy.get_or_insert_with(|| sheet_cache::env_signature(gs));
            let sheet_cache::CollectedLightSheets {
                pieces,
                css_bytes,
                mut font_meta_h,
                font_hint_exact,
                mut doc_base,
            } = sheet_cache::collect_light_sheets(gs, dom, ext_map);
            let shadow_groups = sheet_cache::collect_shadow_groups(gs, dom, ext_map);

            // Hash the sheet slices once in exact concatenated byte order.
            // Hash ONLY distinct shadow sheet identities (`cache_key`), never
            // the `Vec<NodeId>` of owning shadow roots, so adding new component
            // instances sharing an existing constructed sheet keeps outer match
            // and `StyleMemo` caches warm.
            let css_content_hash = sheet_cache::hash_css_pieces(&pieces, css_bytes);
            let css_key = {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                css_content_hash.hash(&mut hasher);
                css_bytes.hash(&mut hasher);
                shadow_groups.len().hash(&mut hasher);
                for g in &shadow_groups {
                    g.cache_key.hash(&mut hasher);
                }
                reg_props_snap.hash(&mut hasher);
                env_sig.hash(&mut hasher);
                hasher.finish()
            };
            let light_css_key = sheet_cache::light_css_cache_key(
                css_content_hash,
                css_bytes,
                &reg_props_snap,
                env_sig,
            );
            let cached: Option<super::state::ParsedSheets> = {
                let mut cache = gs.sheet_parse_cache.borrow_mut();
                if cache.as_ref().is_some_and(|(k, _)| *k == light_css_key) {
                    cache.take().map(|(_, parsed)| parsed)
                } else {
                    None
                }
            };
            let t_css = t0.elapsed();
            let (cache_hit, parsed) = match cached {
                Some(parsed) => {
                    diting_css::props::restore_snapshot(&parsed.3);
                    diting_css::props::sync_js_entries(&reg_props_snap);
                    (true, parsed)
                }
                None => {
                    // Drop any stale parsed sheet & var-rules cache BEFORE parsing the
                    // replacement stylesheet so two multi-MB rule pools never coexist.
                    *gs.sheet_parse_cache.borrow_mut() = None;
                    *gs.var_rules_cache.borrow_mut() = None;
                    let parsed = sheet_cache::parse_css_pieces(
                        &pieces,
                        css_bytes,
                        (viewport_width, viewport_height),
                        gs.media_type,
                        &gs.media_overrides,
                        env_sig,
                        &reg_props_snap,
                    );
                    (false, parsed)
                }
            };
            let font_hint_key = font_hint_exact.then(|| {
                let doc_url = gs.document.url();
                let base = doc_base
                    .get_or_insert_with(|| sheet_base_url(dom, &doc_url))
                    .as_ref();
                base.map(Url::as_str)
                    .unwrap_or(&doc_url)
                    .hash(&mut font_meta_h);
                css_content_hash.hash(&mut font_meta_h);
                css_bytes.hash(&mut font_meta_h);
                font_meta_h.finish()
            });
            if let Some(fk) = fast_key {
                sheet_cache::store_light_sheet_fast(
                    fk,
                    sheet_cache::LightSheetFastVal {
                        css_key,
                        light_css_key,
                        font_hint_key,
                        css_bytes,
                    },
                );
            }
            (
                css_key,
                light_css_key,
                font_hint_key,
                css_bytes,
                shadow_groups,
                cache_hit,
                t_css,
                parsed,
            )
        }
    };
    let base_rules_len = parsed.0.len();
    let mut lease = SheetRulesLease {
        gs,
        key: light_css_key,
        parsed: Some(parsed),
        base_rules_len,
        kf_undo: Vec::new(),
    };
    let t_parse = t0.elapsed();

    let doc_base_str: Option<String> = {
        let doc_url = gs.document.url();
        sheet_base_url(dom, &doc_url)
            .map(|u| u.to_string())
            .or_else(|| (!doc_url.is_empty()).then_some(doc_url))
    };
    let anim_custom_ov = gs.anim_custom_overrides.borrow().clone();
    let can_inc_main = shadow_groups.is_empty()
        && lease
            .parsed
            .as_ref()
            .expect("lease holds parsed sheets")
            .2
            .is_empty()
        && (!solve || (!collect_paint && gs.image_bytes.borrow().is_empty()));
    if can_inc_main {
        *gs.effective_props_snap.borrow_mut() = None;
        if !cache_hit || gs.attr_selector_names.borrow().is_none() {
            let rules = &lease.parsed.as_ref().expect("lease").0;
            *gs.attr_selector_names.borrow_mut() =
                Some(diting_css::collect_selector_attr_names(rules));
        }
        if !solve {
            let parsed_ref = lease.parsed.as_ref().expect("lease holds parsed sheets");
            let styles_map = iframe_run::run_main_inc_styles(
                gs,
                dom,
                &parsed_ref.0,
                &parsed_ref.1,
                (viewport_width, viewport_height),
                css_key,
                doc_base_str.as_deref(),
                anim_custom_ov,
                None,
                true,
            )
            .expect("materialize=true returns styles");
            drop(lease);
            return (
                (
                    std::rc::Rc::new(HashMap::new()),
                    Vec::new(),
                    styles_map,
                    Vec::new(),
                    std::rc::Rc::new(HashMap::new()),
                    Vec::new(),
                    Vec::new(),
                ),
                (0.0, 0.0),
            );
        }
        *gs.geometry_cache.borrow_mut() = None;
        drop(precomputed_styles);
        let sb_hidden = gs.scrollbars_hidden.get();
        gs.web_fonts.borrow_mut().record_doc0_hint(
            dom.main_doc_layout_epoch(),
            gs.layout_rev.get(),
            font_hint_key,
        );
        let (packed, t_styles, solve_src, dirty_cnt, cache_cnt) =
            super::fonts::with_doc_web_fonts_keyed(gs, dom, 0, font_hint_key, || {
                let web_fonts_key = diting_layout::web_fonts::active_web_fonts_key();
                {
                    let parsed_ref = lease.parsed.as_ref().expect("lease holds parsed sheets");
                    iframe_run::run_main_inc_styles(
                        gs,
                        dom,
                        &parsed_ref.0,
                        &parsed_ref.1,
                        (viewport_width, viewport_height),
                        css_key,
                        doc_base_str.as_deref(),
                        anim_custom_ov,
                        Some((sb_hidden, web_fonts_key)),
                        false,
                    );
                }
                drop(lease);
                let t_styles = t0.elapsed();
                let (packed, solve_src, dirty_cnt, cache_cnt) = iframe_run::run_main_inc_solve(
                    gs,
                    dom,
                    (viewport_width, viewport_height),
                    sb_hidden,
                    doc_base_str.as_deref(),
                );
                (packed, t_styles, solve_src, dirty_cnt, cache_cnt)
            });
        let (rects_rc, paint_order, styles_map, local_rc, ink_extent) = packed;
        if trace {
            let t_layout = t0.elapsed();
            let _ = std::io::Write::write_fmt(
                &mut std::io::stderr(),
                format_args!(
                    "[layout-trace] total={:?} solve={} paint=false css_collect={:?} css_parse={:?} compute_styles={:?} layout={:?} css_bytes={} rects={} dirty_rects={} taffy_caches={}\n",
                    t_layout,
                    solve_src,
                    t_css,
                    t_parse - t_css,
                    t_styles - t_parse,
                    t_layout - t_styles,
                    css_bytes,
                    rects_rc.len(),
                    dirty_cnt,
                    cache_cnt,
                ),
            );
        }
        return (
            (
                rects_rc,
                paint_order,
                styles_map,
                Vec::new(),
                local_rc,
                Vec::new(),
                Vec::new(),
            ),
            ink_extent,
        );
    }
    gs.incremental_sessions.borrow_mut().clear_main();
    let mut shadow_ranges: Vec<(usize, usize, Vec<NodeId>)> = Vec::new();
    let used_precomputed = shadow_groups.is_empty() && precomputed_styles.is_some();
    let live_trans_ov = super::dom::live_css_transitions_override(gs);
    let mut styles_map = diting_css::with_doc_base_url(doc_base_str.as_deref(), || {
        diting_layout::with_anim_custom_overrides(anim_custom_ov.clone(), || {
            let trans_guard = gs.css_transitions.borrow();
            let eff_trans = live_trans_ov.as_deref().unwrap_or(&trans_guard);
            if shadow_groups.is_empty() {
                *gs.effective_props_snap.borrow_mut() = None;
                if let Some(pre) = precomputed_styles {
                    pre
                } else {
                    let parsed_ref = lease.parsed.as_ref().expect("lease holds parsed sheets");
                    diting_layout::compute_styles_timed_shared(
                        dom,
                        &parsed_ref.0,
                        &parsed_ref.1,
                        gs.effective_css_time(),
                        eff_trans,
                        (viewport_width, viewport_height),
                        Some(css_key),
                    )
                }
            } else {
                let env_sig = env_sig_lazy.get_or_insert_with(|| sheet_cache::env_signature(gs));
                shadow_ranges.reserve(shadow_groups.len());
                let reg_props_snap = gs.registered_props.borrow().clone();
                let mut shadow_prop_snaps: Vec<diting_css::props::RegistrySnapshot> = Vec::new();
                let inner =
                    std::sync::Arc::make_mut(lease.parsed.as_mut().expect("lease holds sheets"));
                for group in &shadow_groups {
                    let skey = {
                        use std::hash::{Hash, Hasher};
                        let mut h = std::collections::hash_map::DefaultHasher::new();
                        group.cache_key.hash(&mut h);
                        env_sig.hash(&mut h);
                        h.finish()
                    };
                    let parsed_shadow = {
                        let hit = gs.shadow_sheet_parse_cache.borrow_mut().get(skey);
                        match hit {
                            Some(cached) => cached,
                            None => {
                                // Parse shadow sheet inside an isolated props scope so
                                // document `@property` rules are never wiped.
                                let (s_rules, s_kf, s_snap) =
                                    diting_css::props::with_session_props(None, &[], || {
                                        let (r, kf, _) = diting_css::parse_stylesheet_full(
                                            group.css.as_ref(),
                                            (viewport_width, viewport_height),
                                            gs.media_type,
                                            &gs.media_overrides,
                                        );
                                        (r, kf, diting_css::props::registry_snapshot())
                                    });
                                let arc = std::sync::Arc::new((s_rules, s_kf, s_snap));
                                gs.shadow_sheet_parse_cache
                                    .borrow_mut()
                                    .insert(skey, arc.clone());
                                arc
                            }
                        }
                    };
                    if parsed_shadow.2 != diting_css::props::RegistrySnapshot::default() {
                        shadow_prop_snaps.push(parsed_shadow.2.clone());
                    }
                    let start = inner.0.len();
                    inner.0.extend(parsed_shadow.0.iter().cloned());
                    let end = inner.0.len();
                    if start < end {
                        shadow_ranges.push((start, end, group.roots.clone()));
                    }
                    for (k, v) in parsed_shadow.1.iter() {
                        let prev = inner.1.insert(k.clone(), v.clone());
                        lease.kf_undo.push((k.clone(), prev));
                    }
                }
                // CSS Properties & Values 1 §2.1: `@property` rules in shadow trees
                // register globally in tree order (overridden by `CSS.registerProperty`).
                let merged_snap = if !shadow_prop_snaps.is_empty() {
                    let refs: Vec<&diting_css::props::RegistrySnapshot> =
                        shadow_prop_snaps.iter().collect();
                    let m = diting_css::props::merge_snapshots(&inner.3, &refs);
                    diting_css::props::restore_snapshot(&m);
                    diting_css::props::sync_js_entries(&reg_props_snap);
                    *gs.effective_props_snap.borrow_mut() = Some(m.clone());
                    Some(m)
                } else {
                    *gs.effective_props_snap.borrow_mut() = None;
                    None
                };
                let _ = merged_snap;
                diting_layout::compute_styles_shadow_scoped_cached_shared(
                    dom,
                    &inner.0,
                    &inner.1,
                    gs.effective_css_time(),
                    eff_trans,
                    &shadow_ranges,
                    None,
                    (viewport_width, viewport_height),
                    Some(css_key),
                )
            }
        })
    });
    let mut cached_ident = if !used_precomputed {
        diting_layout::last_cascade_layout_identity(dom)
    } else {
        None
    };
    if solve {
        let pass1 = cached_ident.unwrap_or_else(|| layout_identity(&styles_map));
        let struct_epoch = dom.structure_epoch();
        let pass1_matches = gs
            .geometry_cache
            .borrow()
            .as_ref()
            .is_some_and(|(e, _, key)| *e == struct_epoch && *key == pass1);
        if !pass1_matches {
            *gs.geometry_cache.borrow_mut() = None;
        }
        cached_ident = Some(pass1);
    }
    let mut container_extended = false;
    let mut probe_solved = None;
    // @container needs a probe solve. A Mock page skips it and keeps the
    // pass-1 cascade.
    let has_container_candidates = solve
        && !lease.parsed.as_ref().expect("lease").2.is_empty()
        && styles_map
            .values()
            .any(|cs| cs.container_type != diting_css::ContainerType::Normal)
        && diting_layout::container_rules_have_candidates(
            dom,
            &styles_map,
            &lease.parsed.as_ref().expect("lease").2,
        );
    if has_container_candidates {
        let probe_boxes = match gs.geometry_cache.borrow().as_ref() {
            Some((e, solved, _)) if *e == dom.structure_epoch() => solved.dom_boxes(),
            _ => {
                let fonts_probe = diting_layout::diting_fonts::font_book();
                let bytes_map = gs.image_bytes.borrow();
                let network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>> =
                    if bytes_map.is_empty() {
                        None
                    } else {
                        Some(&bytes_map)
                    };
                let doc_url = gs.document.url();
                let probe =
                    diting_layout::with_scrollbars_hidden(gs.scrollbars_hidden.get(), || {
                        diting_layout::layout_solve_with_cache(
                            dom,
                            &styles_map,
                            &fonts_probe,
                            viewport_width,
                            viewport_height,
                            network_bytes,
                            Some(doc_url.as_str()),
                            Some(&gs.image_decode_cache),
                            diting_layout::ImageDecodeMode::DimensionsOnly,
                        )
                    });
                let boxes = probe.dom_boxes();
                probe_solved = Some(probe);
                boxes
            }
        };
        let pre_container_len = lease.parsed.as_ref().expect("lease").0.len();
        let plan = diting_layout::container_plan(
            dom,
            &styles_map,
            &probe_boxes,
            &lease.parsed.as_ref().expect("lease").2,
            pre_container_len,
        );
        drop(probe_boxes);
        if !plan.extra_rules.is_empty() {
            // Drop `probe_solved` and pass-1 `styles_map` immediately before
            // the second cascade + solve so peak memory never doubles.
            probe_solved = None;
            drop(std::mem::take(&mut styles_map));
            let inner = std::sync::Arc::make_mut(lease.parsed.as_mut().expect("lease"));
            inner.0.extend(plan.extra_rules);
            styles_map = diting_css::with_doc_base_url(doc_base_str.as_deref(), || {
                diting_layout::with_anim_custom_overrides(anim_custom_ov, || {
                    let trans_guard = gs.css_transitions.borrow();
                    let eff_trans = live_trans_ov.as_deref().unwrap_or(&trans_guard);
                    if shadow_ranges.is_empty() {
                        diting_layout::compute_styles_gated_shared(
                            dom,
                            &inner.0,
                            &inner.1,
                            gs.effective_css_time(),
                            eff_trans,
                            pre_container_len,
                            &plan.gates,
                            (viewport_width, viewport_height),
                        )
                    } else {
                        diting_layout::compute_styles_shadow_scoped_shared(
                            dom,
                            &inner.0,
                            &inner.1,
                            gs.effective_css_time(),
                            eff_trans,
                            &shadow_ranges,
                            Some((pre_container_len, &plan.gates)),
                            (viewport_width, viewport_height),
                        )
                    }
                })
            });
            *gs.attr_selector_names.borrow_mut() =
                Some(diting_css::collect_selector_attr_names(&inner.0));
            cached_ident = None;
            container_extended = true;
        }
    }
    if !container_extended {
        let rules = &lease.parsed.as_ref().expect("lease").0;
        if !shadow_ranges.is_empty() || !cache_hit || gs.attr_selector_names.borrow().is_none() {
            *gs.attr_selector_names.borrow_mut() =
                Some(diting_css::collect_selector_attr_names(rules));
        }
    }
    // Truncate temporary shadow/@container rules and restore `sheet_parse_cache`
    // BEFORE running Taffy layout solve or returning.
    drop(lease);
    drop(shadow_ranges);
    let t_styles = t0.elapsed();
    // Finite animations span delay + duration * iterations. An endless one
    // can't pin a length on its own, so it contributes nothing unless it is
    // the only animation — then one full cycle keeps the extent the
    // single-cycle sampler used to report (a -t pin overrides anyway).
    // Registered transitions join the extent: a clip must run long enough
    // to show them finish.
    let mut css_extent = 0.0f64;
    let mut endless_cycle = 0.0f64;
    let skip_anim_scan = !used_precomputed
        && !container_extended
        && diting_layout::last_cascade_has_animation(dom) == Some(false);
    if !skip_anim_scan {
        for a in styles_map.values().filter_map(|cs| cs.animation.as_ref()) {
            if a.iterations.is_finite() {
                css_extent = css_extent.max((a.delay + a.duration * a.iterations) as f64);
            } else {
                endless_cycle = endless_cycle.max((a.delay + a.duration) as f64);
            }
        }
    }
    for tr in gs.css_transitions.borrow().iter() {
        css_extent = css_extent.max(tr.start + (tr.delay + tr.duration) as f64);
    }
    if css_extent <= 0.0 {
        css_extent = endless_cycle;
    }
    gs.css_extent.set(css_extent);
    // Clear focus when the focused element or any flat-tree ancestor becomes
    // `display: none` via cascade (CSS Selectors 4 / HTML focus fixup).
    if let Some(focused) = dom.focused_node() {
        let mut cur = Some(focused);
        let mut hidden = false;
        while let Some(id) = cur {
            if styles_map
                .get(&id)
                .is_some_and(|st| st.display == Some(diting_css::Display::None))
            {
                hidden = true;
                break;
            }
            cur = flat_parent(dom, id);
        }
        if hidden {
            dom.set_focus_visible(None, false, None);
        }
    }
    if !solve {
        return (
            (
                std::rc::Rc::new(HashMap::new()),
                Vec::new(),
                styles_map,
                Vec::new(),
                std::rc::Rc::new(HashMap::new()),
                Vec::new(),
                Vec::new(),
            ),
            (0.0, 0.0),
        );
    }
    let fonts = diting_layout::diting_fonts::font_book();
    // Solve-vs-collect split (#395): the taffy solve is cached keyed by the
    // tree epoch. A paint-only style write (transform/opacity — the choke
    // point in op_dom_inner) and a class/id write drop the collected cache
    // but keep this one. Reuse requires the paint-stripped final cascade to
    // match the one the solve was built from, so a color class re-collects
    // and a width class re-solves. Structural writes, image bytes, and
    // viewport moves drop both caches.
    let struct_epoch = dom.structure_epoch();
    let ident = cached_ident.unwrap_or_else(|| layout_identity(&styles_map));
    let reuse = gs
        .geometry_cache
        .borrow()
        .as_ref()
        .is_some_and(|(e, _, key)| *e == struct_epoch && *key == ident);
    let solve_src = if reuse { "cached" } else { "full" };
    gs.web_fonts.borrow_mut().record_doc0_hint(
        dom.main_doc_layout_epoch(),
        gs.layout_rev.get(),
        font_hint_key,
    );
    let ((rects, items, paint_order, local_geom, sticky_spans, scroller_spans), ink_extent) =
        super::fonts::with_doc_web_fonts_keyed(gs, dom, 0, font_hint_key, || {
            let collect_from =
                |solved: &diting_layout::SolvedGeometry, styles: &diting_layout::SharedStyleMap| {
                    if collect_paint {
                        let canvases = gs.canvas_images.borrow();
                        let run = diting_layout::layout_collect_with_images(
                            dom,
                            styles,
                            &fonts,
                            solved,
                            viewport_width,
                            Some(&canvases),
                        );
                        let ink = diting_layout::paint::text_ink_extent(&run.1);
                        (run, ink)
                    } else {
                        let (rects, paint_order, local_geom, ink) =
                            diting_layout::layout_collect_geometry(
                                dom,
                                styles,
                                &fonts,
                                solved,
                                viewport_width,
                            );
                        (
                            (
                                rects,
                                Vec::new(),
                                paint_order,
                                local_geom,
                                Vec::new(),
                                Vec::new(),
                            ),
                            ink,
                        )
                    }
                };
            if reuse {
                if collect_paint {
                    let mut guard = gs.geometry_cache.borrow_mut();
                    let (_, solved, _) = guard.as_mut().expect("freshness checked above");
                    upgrade_solved_images(gs, solved);
                }
                let guard = gs.geometry_cache.borrow();
                let (_, solved, _) = guard.as_ref().expect("freshness checked above");
                solved.annotate_styles_shared(&mut styles_map);
                collect_from(solved, &styles_map)
            } else {
                // Drop any stale geometry cache BEFORE running `layout_solve`
                // so old and new TaffyTree / decoded image maps never coexist.
                *gs.geometry_cache.borrow_mut() = None;
                let bytes_map = gs.image_bytes.borrow();
                let network_bytes = (!bytes_map.is_empty()).then_some(&*bytes_map);
                let doc_url = gs.document.url();
                let decode_mode = if collect_paint {
                    diting_layout::ImageDecodeMode::FullRgba
                } else {
                    diting_layout::ImageDecodeMode::DimensionsOnly
                };
                let mut solved = match probe_solved.take() {
                    Some(probe) if !container_extended => probe,
                    _ => diting_layout::with_scrollbars_hidden(gs.scrollbars_hidden.get(), || {
                        diting_layout::layout_solve_with_cache(
                            dom,
                            &styles_map,
                            &fonts,
                            viewport_width,
                            viewport_height,
                            network_bytes,
                            Some(doc_url.as_str()),
                            Some(&gs.image_decode_cache),
                            decode_mode,
                        )
                    }),
                };
                if collect_paint {
                    solved.upgrade_images_for_paint(&gs.image_decode_cache, network_bytes);
                }
                drop(bytes_map);
                gs.solves.set(gs.solves.get() + 1);
                solved.annotate_styles_shared(&mut styles_map);
                let out = collect_from(&solved, &styles_map);
                *gs.geometry_cache.borrow_mut() = Some((struct_epoch, solved, ident));
                out
            }
        });
    if trace {
        let t_layout = t0.elapsed();
        let _ = std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!(
                "[layout-trace] total={:?} solve={} paint={} css_collect={:?} css_parse={:?} compute_styles={:?} layout={:?} css_bytes={} rects={}\n",
                t_layout,
                solve_src,
                collect_paint,
                t_css,
                t_parse - t_css,
                t_styles - t_parse,
                t_layout - t_styles,
                css_bytes,
                rects.len(),
            ),
        );
    }
    (
        pack_layout_run(
            rects,
            paint_order,
            styles_map,
            items,
            local_geom,
            sticky_spans,
            scroller_spans,
        ),
        ink_extent,
    )
}

#[cfg(feature = "screenshot")]
fn pack_layout_run(
    rects: HashMap<NodeId, diting_layout::Rect>,
    paint_order: Vec<NodeId>,
    styles_map: diting_layout::SharedStyleMap,
    items: Vec<diting_layout::PaintItem>,
    local_geom: HashMap<NodeId, (diting_layout::Rect, [f32; 6])>,
    sticky_spans: Vec<diting_layout::StickySpan>,
    scroller_spans: Vec<diting_layout::StickySpan>,
) -> LayoutRun {
    (
        super::dom_style::pack_rects_rc(rects),
        paint_order,
        styles_map,
        items,
        super::dom_style::pack_local_geom_rc(local_geom),
        sticky_spans,
        scroller_spans,
    )
}

#[cfg(feature = "screenshot")]
const LAYOUT_BURST_FREEZE_NODES: usize = 600;

#[cfg(feature = "screenshot")]
fn compute_burst_cooldown(
    prev: Option<(std::time::Instant, std::time::Duration, u32)>,
    solve_start: std::time::Instant,
    solve_elapsed: std::time::Duration,
) -> (std::time::Duration, u32) {
    const LAYOUT_BURST_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);
    const LAYOUT_BURST_THRESHOLD: u32 = 2;
    let gap_since_prev = prev.map(|(t, _, _)| solve_start.saturating_duration_since(t));
    let burst_count = match (prev, gap_since_prev) {
        (Some((_, prev_cooldown, count)), Some(gap))
            if gap.saturating_sub(prev_cooldown) < LAYOUT_BURST_WINDOW =>
        {
            count.saturating_add(1)
        }
        _ => 1,
    };
    let cooldown = if burst_count >= LAYOUT_BURST_THRESHOLD {
        solve_elapsed.saturating_mul(8).clamp(
            std::time::Duration::from_millis(80),
            std::time::Duration::from_millis(1200),
        )
    } else {
        std::time::Duration::ZERO
    };
    (cooldown, burst_count)
}

#[cfg(feature = "screenshot")]
fn clear_layout_cache_slot(gs: &JsState) {
    *gs.layout_cache.borrow_mut() = None;
    gs.layout_paint_ready.set(false);
    gs.layout_text_ink_extent.set((0.0, 0.0));
}

/// Deterministic 128-bit digest of the paint-stripped cascade, sorted by node
/// id. Two of these compare equal when a class flip cannot move boxes. Stored
/// beside the solve (24 bytes total) so the next run decides without cloning
/// every element's `ComputedStyle`.
#[cfg(feature = "screenshot")]
pub(super) fn layout_identity(styles: &diting_layout::SharedStyleMap) -> LayoutIdentity {
    diting_layout::compute_layout_identity(styles)
}

/// Run one layout pass only when the memoized run is stale for the tree's
/// current epoch; callers then read their slice from the (now fresh) cache.
///
/// Freshness must be checked separately from membership: a nid absent from
/// the rects map is a legitimate miss on a FRESH cache (boxless element —
/// <head>, display:none, svg children under the svg v1 one-box model).
/// Treating "absent" as "stale" re-ran the whole page layout per boxless
/// lookup; on svg-heavy pages (archify artifacts: ~530 boxless svg nodes) a
/// single elementFromPoint walk re-laid-out the page hundreds of times and
/// tripped the 10s eval watchdog — surfacing as silent `null` eval results
/// and dead clicks.
#[cfg(feature = "screenshot")]
pub(crate) fn ensure_layout_run(gs: &JsState, dom: &DomTree, epoch: u64) -> u64 {
    ensure_layout_run_needed(gs, dom, epoch, None)
}

/// Run (or reuse) the style cascade for the live DOM and pass the computed
/// styles map, resolved document base URL, and `(dom_epoch, layout_rev)` stamp
/// directly to `f` in Rust — avoiding V8 `querySelectorAll("*")` +
/// `getComputedStyle(el)` FFI round-trips on large pages.
#[cfg(feature = "screenshot")]
pub(crate) fn with_computed_styles_map<R>(
    gs: &JsState,
    f: impl FnOnce(&DomTree, &diting_layout::SharedStyleMap, Option<Url>, (u64, u64)) -> R,
) -> Option<R> {
    let dom = gs.dom.as_ref()?;
    let epoch = dom.main_doc_layout_epoch();
    let rev = gs.css_style_rev.get();
    let base = sheet_base_url(dom, &gs.document.url());
    let epoch = ensure_styles_needed(gs, dom, epoch, None);
    let real_layout = gs.layout_policy.uses_real_layout();
    if real_layout {
        let lc = gs.layout_cache.borrow();
        if let Some((e, run)) = lc.as_ref()
            && *e == epoch
        {
            return Some(f(dom, &run.2, base, (epoch, rev)));
        }
    }
    let sc = gs.style_cache.borrow();
    if let Some((e, styles)) = sc.as_ref()
        && *e == epoch
    {
        return Some(f(dom, styles, base, (epoch, rev)));
    }
    None
}

#[cfg(feature = "screenshot")]
pub(crate) fn ensure_styles_needed(
    gs: &JsState,
    dom: &DomTree,
    epoch: u64,
    needed_style: Option<NodeId>,
) -> u64 {
    let prev = gs.last_layout_solve_at.get();
    let in_cooldown = dom.len() > LAYOUT_BURST_FREEZE_NODES
        && prev.is_some_and(|(t, cooldown, _)| t.elapsed() < cooldown);
    let real_layout = gs.layout_policy.uses_real_layout();
    if real_layout {
        let layout_fresh = gs.layout_cache.borrow().as_ref().is_some_and(|(e, run)| {
            *e == epoch
                && needed_style.is_none_or(|nid| run.2.contains_key(&nid))
                && !(gs.layout_burst_borrowed.get() && !in_cooldown)
        });
        if layout_fresh {
            return epoch;
        }
    }
    let style_fresh = gs.style_cache.borrow().as_ref().is_some_and(|(e, styles)| {
        *e == epoch
            && needed_style.is_none_or(|nid| styles.contains_key(&nid))
            && !(gs.layout_burst_borrowed.get() && !in_cooldown)
    });
    if style_fresh {
        return epoch;
    }
    if dom.len() > LAYOUT_BURST_FREEZE_NODES
        && (in_cooldown || (!real_layout && gs.mock_cascade_done.get()))
    {
        // Take in its own statement (edition 2021 borrow lifetimes).
        let taken = gs.style_cache.borrow_mut().take();
        if let Some((cached_epoch, styles)) = taken {
            let covers_needed = needed_style.is_none_or(|nid| styles.contains_key(&nid));
            let was_dropped = cached_epoch == u64::MAX || gs.layout_burst_borrowed.get();
            if in_cooldown || (!was_dropped && covers_needed) {
                if was_dropped || real_layout {
                    gs.layout_burst_borrowed.set(true);
                }
                *gs.style_cache.borrow_mut() = Some((epoch, styles));
                return epoch;
            }
        }
    }
    // Drop stale style cache (and any epoch-stale layout cache outside cooldown)
    // BEFORE running the fresh cascade so two full ComputedStyle maps never coexist.
    *gs.style_cache.borrow_mut() = None;
    if !in_cooldown
        && gs
            .layout_cache
            .borrow()
            .as_ref()
            .is_some_and(|(e, _)| *e != epoch)
    {
        clear_layout_cache_slot(gs);
    }
    let pre_dom_epoch = dom.main_doc_layout_epoch();
    let solve_start = std::time::Instant::now();
    let (run, _) = layout_run_all(gs, dom, LayoutMode::StyleOnly, None);
    let stored_epoch = if epoch == pre_dom_epoch {
        dom.main_doc_layout_epoch()
    } else {
        epoch
    };
    let (cooldown, burst_count) = compute_burst_cooldown(prev, solve_start, solve_start.elapsed());
    if !real_layout {
        gs.mock_cascade_done.set(true);
        gs.last_layout_solve_at
            .set(Some((std::time::Instant::now(), cooldown, burst_count)));
    }
    gs.layout_burst_borrowed.set(false);
    *gs.style_cache.borrow_mut() = Some((stored_epoch, run.2));
    stored_epoch
}

#[cfg(feature = "screenshot")]
pub(crate) fn ensure_layout_run_needed(
    gs: &JsState,
    dom: &DomTree,
    epoch: u64,
    needed_style: Option<NodeId>,
) -> u64 {
    if !gs.layout_policy.uses_real_layout() {
        return ensure_styles_needed(gs, dom, epoch, needed_style);
    }
    let prev = gs.last_layout_solve_at.get();
    let in_cooldown = dom.len() > LAYOUT_BURST_FREEZE_NODES
        && prev.is_some_and(|(t, cooldown, _)| t.elapsed() < cooldown);
    let epoch_matches = gs.layout_cache.borrow().as_ref().map(|(e, _)| *e == epoch) == Some(true);
    let stale = !epoch_matches || (gs.layout_burst_borrowed.get() && !in_cooldown);
    if stale {
        if in_cooldown {
            let taken = gs.layout_cache.borrow_mut().take();
            if let Some((_, run)) = taken {
                gs.layout_burst_borrowed.set(true);
                *gs.layout_cache.borrow_mut() = Some((epoch, run));
                *gs.style_cache.borrow_mut() = None;
                return epoch;
            }
        }
        clear_layout_cache_slot(gs);
        let pre_styles = gs
            .style_cache
            .borrow_mut()
            .take()
            .and_then(|(e, s)| (e == epoch && !gs.layout_burst_borrowed.get()).then_some(s));
        let struct_epoch = dom.structure_epoch();
        if gs
            .geometry_cache
            .borrow()
            .as_ref()
            .is_some_and(|(e, _, _)| *e != struct_epoch)
        {
            *gs.geometry_cache.borrow_mut() = None;
        }
        let pre_dom_epoch = dom.main_doc_layout_epoch();
        let solve_start = std::time::Instant::now();
        let (run, ink) = layout_run_all(gs, dom, LayoutMode::GeometryOnly, pre_styles);
        let stored_epoch = if epoch == pre_dom_epoch {
            dom.main_doc_layout_epoch()
        } else {
            epoch
        };
        let (cooldown, burst_count) =
            compute_burst_cooldown(prev, solve_start, solve_start.elapsed());
        gs.layout_burst_borrowed.set(false);
        *gs.layout_cache.borrow_mut() = Some((stored_epoch, run));
        gs.layout_paint_ready.set(false);
        gs.layout_text_ink_extent.set(ink);
        *gs.style_cache.borrow_mut() = None;
        gs.last_layout_solve_at
            .set(Some((std::time::Instant::now(), cooldown, burst_count)));
        return stored_epoch;
    }
    epoch
}

/// Ensure `gs.layout_cache` carries full paint items (`Vec<PaintItem>`, sticky
/// & scroller spans, and compiled SVG render ops) for `epoch`.
///
/// When geometry-only layout already solved `epoch`, this lazily collects paint
/// items directly against the cached `geometry_cache` without re-cascading or
/// re-solving Taffy. Used ONLY by paint/raster/text-geom consumers (`/screenshot`,
/// `band.rs`, `text_geom.rs`, and SVG-descendant geometry fallback).
#[cfg(feature = "screenshot")]
pub(crate) fn ensure_paint_layout_run(gs: &JsState, dom: &DomTree, epoch: u64) -> u64 {
    if !gs.layout_policy.uses_real_layout() {
        return ensure_styles_needed(gs, dom, epoch, None);
    }
    let epoch_matches = gs.layout_cache.borrow().as_ref().map(|(e, _)| *e == epoch) == Some(true);
    let fresh = epoch_matches && !gs.layout_burst_borrowed.get();
    if fresh && gs.layout_paint_ready.get() {
        return epoch;
    }
    // Lazy upgrade: geometry-only layout already ran for `epoch` and either
    // `geometry_cache` or `incremental_sessions.main` holds the live
    // `SolvedGeometry` — collect paint items on demand without re-cascading or
    // re-solving.
    let struct_epoch = dom.structure_epoch();
    let geom_fresh = gs
        .geometry_cache
        .borrow()
        .as_ref()
        .is_some_and(|(e, _, _)| *e == struct_epoch);
    if fresh
        && let Some(upgraded_epoch) =
            iframe_run::lazy_upgrade_main_paint(gs, dom, epoch, geom_fresh)
    {
        return upgraded_epoch;
    }
    clear_layout_cache_slot(gs);
    let pre_styles = gs
        .style_cache
        .borrow_mut()
        .take()
        .and_then(|(e, s)| (e == epoch && !gs.layout_burst_borrowed.get()).then_some(s));
    if !geom_fresh {
        *gs.geometry_cache.borrow_mut() = None;
    }
    let pre_dom_epoch = dom.main_doc_layout_epoch();
    let (run, ink) = layout_run_all(gs, dom, LayoutMode::WithPaint, pre_styles);
    let stored_epoch = if epoch == pre_dom_epoch {
        dom.main_doc_layout_epoch()
    } else {
        epoch
    };
    gs.layout_burst_borrowed.set(false);
    *gs.layout_cache.borrow_mut() = Some((stored_epoch, run));
    gs.layout_paint_ready.set(true);
    gs.layout_text_ink_extent.set(ink);
    *gs.style_cache.borrow_mut() = None;
    gs.last_layout_solve_at.set(Some((
        std::time::Instant::now(),
        std::time::Duration::ZERO,
        1,
    )));
    stored_epoch
}

#[cfg(feature = "screenshot")]
pub(crate) use super::hit_test::{
    flat_parent, is_element_scroller, is_in_viewport_fixed_subtree, is_viewport_fixed,
    sticky_scrollport, sticky_shifts,
};

/// The page's text-ink extent alone ((width, height) in CSS px), from the
/// same memoized layout run every band paint shares. For bare-text bodies —
/// no element boxes past the stretched html/body — this is the only true
/// extent; the print pump reads it as its content-height fallback when
/// scrollHeight sits at the viewport clamp.
#[cfg(feature = "screenshot")]
pub fn text_ink_extent(gs: &JsState) -> Option<(f32, f32)> {
    let dom = gs.dom.as_ref()?;
    let epoch = ensure_layout_run(gs, dom, dom.main_doc_layout_epoch());
    let guard = gs.layout_cache.borrow();
    let _ = guard.as_ref().filter(|(e, _)| *e == epoch)?;
    Some(gs.layout_text_ink_extent.get())
}

#[cfg(feature = "screenshot")]
fn collect_subdoc_css(gs: &JsState, dom: &DomTree, root: NodeId, base_url: &str) -> String {
    // Clear stale iframe layout run before rebuilding to avoid 2x peak.
    *gs.iframe_layout_cache.borrow_mut() = None;
    *gs.iframe_style_cache.borrow_mut() = None;
    let mut css = String::new();
    let mut nodes = Vec::new();
    if dom.with_node(root, |n| n.is_element()).unwrap_or(false) {
        nodes.push(root);
    }
    nodes.extend(dom.descendants(root));
    let fallback_base = if base_url.is_empty() {
        gs.document.url()
    } else {
        base_url.to_string()
    };
    let parsed_base = url::Url::parse(&fallback_base).ok();
    for el in nodes {
        let meta = dom.with_node(el, |n| {
            let tag = n.as_element()?.local.to_ascii_lowercase();
            if &*tag != "style" && &*tag != "link" {
                return None;
            }
            if &*tag == "link" && n.get_attribute("disabled").is_some() {
                return None;
            }
            Some((
                tag,
                n.get_attribute("rel").map(|v| v.to_ascii_lowercase()),
                n.get_attribute("href").map(|v| v.to_string()),
                n.get_attribute("media")
                    .map(str::trim)
                    .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("all"))
                    .map(|m| m.to_string()),
            ))
        });
        let Some((tag, rel, href, media)) = meta.flatten() else {
            continue;
        };
        let push_sheet = |out: &mut String, body: &str, media: Option<&str>| {
            if let Some(mq) = media {
                out.push_str("@media ");
                out.push_str(mq);
                out.push_str(" {\n");
                out.push_str(body);
                out.push_str("\n}\n");
            } else {
                out.push_str(body);
                out.push('\n');
            }
        };
        match &*tag {
            "style" => match gs
                .ext_sheets
                .borrow()
                .get(&format!("\u{0}style:{}", el.raw()))
                .and_then(|v| v.strip_prefix('\u{2}'))
            {
                Some(edited) => push_sheet(&mut css, edited, media.as_deref()),
                None => push_sheet(&mut css, &dom.text_content(el), media.as_deref()),
            },
            "link" => {
                let is_sheet = rel.as_deref().is_some_and(|r| {
                    let has_sheet = r.split_ascii_whitespace().any(|t| t == "stylesheet");
                    let is_alt = r.split_ascii_whitespace().any(|t| t == "alternate");
                    has_sheet && !is_alt
                });
                if !is_sheet {
                    continue;
                }
                if let Some(edited) = gs
                    .ext_sheets
                    .borrow()
                    .get(&format!("\u{0}link:{}", el.raw()))
                    .and_then(|v| v.strip_prefix('\u{2}'))
                {
                    push_sheet(&mut css, edited, media.as_deref());
                    continue;
                }
                let Some(href) = href.filter(|h| !h.is_empty()) else {
                    continue;
                };
                let abs = parsed_base
                    .as_ref()
                    .and_then(|b| b.join(&href).ok())
                    .map(|u| u.to_string());
                let Some(abs) = abs else { continue };
                if let Some(body) = gs.ext_sheets.borrow().get(&abs) {
                    push_sheet(&mut css, body, media.as_deref());
                }
            }
            _ => {}
        }
    }
    css
}

#[cfg(feature = "screenshot")]
pub(crate) fn export_computed_styles_map<R>(
    gs: &JsState,
    dom: &DomTree,
    frame_roots: &[(NodeId, String)],
    f: impl FnOnce(&diting_layout::SharedStyleMap, &HashSet<NodeId>) -> R,
) -> Option<R> {
    // Markdown visibility projection only reads `ComputedStyle` (never Taffy
    // rects, Swash glyph shaping, or paint display lists), and MUST run a
    // fresh CSS cascade (`solve = false`) rather than reading `layout_cache`
    // or `style_cache`: both caches re-stamp stale maps under burst/mock
    // freezes (`LAYOUT_BURST_FREEZE` / `MOCK_CASCADE_FREEZE`), which would
    // hide containers revealed during SPA hydration.
    let epoch = dom.main_doc_layout_epoch();
    let layout_already_fresh = gs.layout_policy.uses_real_layout()
        && !gs.layout_burst_borrowed.get()
        && gs
            .layout_cache
            .borrow()
            .as_ref()
            .is_some_and(|(e, _)| *e == epoch);
    if !layout_already_fresh {
        *gs.style_cache.borrow_mut() = None;
    }
    let (mut run, _) = layout_run_all(gs, dom, LayoutMode::StyleOnly, None);
    let mut hover_revealed = gs
        .sheet_parse_cache
        .borrow()
        .as_ref()
        .map(|(_, parsed)| super::hover_reveal::collect_hover_revealed_nodes(dom, &parsed.0, None))
        .unwrap_or_default();
    if frame_roots.is_empty() {
        let out = f(&run.2, &hover_revealed);
        if layout_already_fresh {
            *gs.style_cache.borrow_mut() = None;
        } else {
            *gs.style_cache.borrow_mut() = Some((epoch, run.2));
        }
        return Some(out);
    }
    let main_styles = (!layout_already_fresh).then(|| run.2.clone());
    let saved_props = diting_css::props::registry_snapshot();
    for (frame_root, frame_base) in frame_roots {
        diting_css::props::restore_snapshot(&diting_css::props::RegistrySnapshot::default());
        let frame_css = collect_subdoc_css(gs, dom, *frame_root, frame_base);
        let (rules, keyframes) = diting_css::parse_stylesheet_timed_with(
            &frame_css,
            gs.viewport,
            gs.media_type,
            &gs.media_overrides,
        );
        let sub_styles = diting_layout::compute_styles_timed_within_shared(
            dom,
            &rules,
            &keyframes,
            gs.effective_css_time(),
            *frame_root,
            &[],
            gs.viewport,
        );
        hover_revealed.extend(super::hover_reveal::collect_hover_revealed_nodes(
            dom,
            &rules,
            Some(*frame_root),
        ));
        run.2.extend(sub_styles);
    }
    diting_css::props::restore_snapshot(&saved_props);
    let out = f(&run.2, &hover_revealed);
    if let Some(main_styles) = main_styles {
        *gs.style_cache.borrow_mut() = Some((epoch, main_styles));
    } else {
        *gs.style_cache.borrow_mut() = None;
    }
    Some(out)
}

#[cfg(all(test, feature = "screenshot"))]
mod tests {
    use super::*;

    #[test]
    fn track_d_persistent_layout_session_incremental_main_and_iframe() {
        let dom = diting_dom::parse_html(
            "<html><head><style>\
             body { margin: 0; }\
             .card { width: 100px; height: 24px; color: black; }\
             #target { width: 100px; height: 30px; color: black; }\
             #target:hover { color: red; }\
             #target.wide { width: 240px; height: 60px; }\
             </style></head><body>\
             <div class='card'>a</div><div class='card'>b</div>\
             <div class='card'>c</div><div class='card'>d</div>\
             <div class='card'>e</div><div class='card'>f</div>\
             <div class='card'>g</div><div class='card'>h</div>\
             <div id='target'>leaf</div>\
             </body></html>",
        );
        let gs = JsState {
            layout_policy: crate::LayoutPolicy::OnDemand,
            viewport: (800.0, 600.0),
            ..Default::default()
        };
        let target = dom.get_element_by_id("target").unwrap();

        // 1. Cold solve populates main PersistentLayoutSession with warm Taffy caches.
        ensure_layout_run(&gs, &dom, dom.layout_epoch());
        assert_eq!(gs.solves.get(), 1);
        {
            let sessions = gs.incremental_sessions.borrow();
            let main = sessions.main.as_ref().expect("main session populated");
            assert!(
                main.session.live_taffy_cache_count() > 0,
                "Taffy caches must stay live after cold solve"
            );
        }
        let w0 = gs
            .layout_cache
            .borrow()
            .as_ref()
            .and_then(|(_, r)| r.0.get(&target).map(|b| b[2]))
            .unwrap();
        assert!((w0 - 100.0).abs() < 0.5, "initial width={w0}");

        // 2. Paint-only :hover uses incremental Case 1 without incrementing solves.
        dom.set_hovered_node(Some(target));
        ensure_layout_run(&gs, &dom, dom.layout_epoch());
        assert_eq!(gs.solves.get(), 1, "paint-only hover must not run Taffy");
        {
            let sessions = gs.incremental_sessions.borrow();
            let main = sessions.main.as_ref().expect("main session alive");
            assert!(main.session.last_used_incremental_solve());
            assert!(
                !main.dirty_visual_rects.is_empty(),
                "paint-only hover must emit dirty_visual_rects"
            );
        }

        // 3. Localized leaf layout mutation hits incremental Case 2 & updates rect.
        dom.set_attribute_noted(target, "class", "wide");
        gs.drop_layout();
        ensure_layout_run(&gs, &dom, dom.layout_epoch());
        assert_eq!(gs.solves.get(), 2, "layout change must solve");
        {
            let sessions = gs.incremental_sessions.borrow();
            let main = sessions.main.as_ref().expect("main session alive");
            assert!(
                main.session.last_used_incremental_solve(),
                "localized leaf edit must use incremental Taffy solve"
            );
            assert!(!main.dirty_visual_rects.is_empty());
            assert!(main.session.live_taffy_cache_count() > 0);
        }
        let w1 = gs
            .layout_cache
            .borrow()
            .as_ref()
            .and_then(|(_, r)| r.0.get(&target).map(|b| b[2]))
            .unwrap();
        assert!((w1 - 240.0).abs() < 0.5, "updated width={w1}");

        // 4. Orphan iframe subtree uses bounded-LRU PersistentLayoutSession & purges synchronously.
        let mk_el = |tag: &str| dom.new_plain_html_element(tag.into(), false);
        let ihtml = mk_el("html");
        dom.set_subdoc_root(ihtml, true);
        let ihead = mk_el("head");
        let istyle = mk_el("style");
        dom.append_text(
            istyle,
            "body{margin:0}.row{width:100px;height:20px}\
             #ibox{width:80px;height:30px}#ibox.grow{width:190px;height:50px}",
        );
        dom.append_child(ihead, istyle);
        let ibody = mk_el("body");
        for _ in 0..8 {
            let r = mk_el("div");
            dom.set_attribute_noted(r, "class", "row");
            dom.append_child(ibody, r);
        }
        let ibox = mk_el("div");
        dom.set_attribute_noted(ibox, "id", "ibox");
        dom.append_child(ibody, ibox);
        dom.append_child(ihtml, ihead);
        dom.append_child(ihtml, ibody);

        let r_cold = iframe_run::iframe_layout_run_opts(&gs, &dom, ihtml, 400.0, 300.0, false);
        let b0 = r_cold.0.get(&ibox).copied().expect("iframe box rect");
        assert!((b0[2] - 80.0).abs() < 0.5 && (b0[3] - 30.0).abs() < 0.5);
        assert_eq!(gs.incremental_sessions.borrow().iframes.len(), 1);

        dom.set_attribute_noted(ibox, "class", "grow");
        let r_inc = iframe_run::iframe_layout_run_opts(&gs, &dom, ihtml, 400.0, 300.0, false);
        let b1 = r_inc
            .0
            .get(&ibox)
            .copied()
            .expect("iframe box updated rect");
        assert!((b1[2] - 190.0).abs() < 0.5 && (b1[3] - 50.0).abs() < 0.5);
        {
            let sessions = gs.incremental_sessions.borrow();
            let (_, slot) = sessions
                .iframes
                .iter()
                .find(|(r, _)| *r == ihtml)
                .expect("iframe session alive");
            assert!(
                slot.session.last_used_incremental_solve(),
                "localized iframe leaf edit must use incremental Taffy solve"
            );
            assert!(!slot.dirty_visual_rects.is_empty());
        }

        // Synchronous iframe teardown purge drops the iframe PersistentLayoutSession.
        iframe_run::purge_iframe_caches(&gs, ihtml);
        assert!(gs.incremental_sessions.borrow().iframes.is_empty());
        assert!(gs.iframe_layout_cache.borrow().is_none());
    }

    #[test]
    fn layout_cache_population_clears_redundant_style_cache() {
        let dom = diting_dom::parse_html(
            "<html><head><style>.hide{display:none}.up{text-transform:uppercase}</style></head>\
             <body><a id='x'><span class='up'>hello</span><span class='hide'>secret</span></a></body></html>",
        );
        let gs = JsState {
            layout_policy: crate::LayoutPolicy::OnDemand,
            ..Default::default()
        };
        let a = dom.query_selector("#x").unwrap().unwrap();
        let epoch = dom.layout_epoch();

        // Warm style_cache first via style-only path.
        ensure_styles_needed(&gs, &dom, epoch, Some(a));
        assert!(gs.style_cache.borrow().is_some());
        assert!(gs.layout_cache.borrow().is_none());

        // Populating full layout_cache must drop the now-redundant style_cache.
        ensure_layout_run(&gs, &dom, epoch);
        assert!(gs.layout_cache.borrow().is_some());
        assert!(
            gs.style_cache.borrow().is_none(),
            "populating layout_cache must clear redundant style_cache"
        );

        // Consumers (innerText) still read styles cleanly from layout_cache without repopulating style_cache.
        let txt = super::super::inner_text::inner_text_native(&gs, &dom, a)
            .expect("innerText resolves from layout_cache");
        assert_eq!(txt, "HELLO");
        assert!(gs.style_cache.borrow().is_none());
    }

    #[test]
    fn geometry_only_layout_skips_paint_items_and_lazy_upgrades_without_resolving() {
        let dom = diting_dom::parse_html(
            "<html><body style='margin:0'>\
             <svg id='s' width='60' height='40'><rect id='r' x='2' y='3' width='20' height='10' fill='red'/></svg>\
             <div id='b' style='width:120px;height:50px;background:#0f0'>hello</div>\
             </body></html>",
        );
        let gs = JsState {
            layout_policy: crate::LayoutPolicy::OnDemand,
            ..Default::default()
        };
        let b = dom.query_selector("#b").unwrap().unwrap();
        let s = dom.query_selector("#s").unwrap().unwrap();
        let r = dom.query_selector("#r").unwrap().unwrap();
        let epoch = dom.layout_epoch();

        // Geometry-only layout solves Taffy and populates rects, but leaves PaintItem list empty.
        ensure_layout_run(&gs, &dom, epoch);
        assert_eq!(gs.solves.get(), 1);
        assert!(!gs.layout_paint_ready.get());
        {
            let guard = gs.layout_cache.borrow();
            let (_, run) = guard.as_ref().expect("layout_cache populated");
            assert!(
                run.3.is_empty(),
                "geometry-only layout must not compile PaintItems or SVGs"
            );
            let b_rect = run.0.get(&b).copied().expect("div rect");
            assert!((b_rect[2] - 120.0).abs() < 0.5);
            assert!((b_rect[3] - 50.0).abs() < 0.5);
            let s_rect = run.0.get(&s).copied().expect("svg box rect");
            assert!((s_rect[2] - 60.0).abs() < 0.5);
            assert!((s_rect[3] - 40.0).abs() < 0.5);
            assert!(!run.0.contains_key(&r), "svg child waits for paint collect");
        }

        // Lazy paint upgrade reuses cached geometry_cache without running a second Taffy solve.
        ensure_paint_layout_run(&gs, &dom, epoch);
        assert_eq!(
            gs.solves.get(),
            1,
            "lazy paint upgrade must reuse cached SolvedGeometry"
        );
        assert!(gs.layout_paint_ready.get());
        {
            let guard = gs.layout_cache.borrow();
            let (_, run) = guard.as_ref().expect("layout_cache populated");
            assert!(
                run.3
                    .iter()
                    .any(|it| matches!(it, diting_layout::PaintItem::Svg { .. })),
                "paint upgrade must compile SVG paint items"
            );
            assert!(
                run.0.contains_key(&r),
                "paint upgrade publishes SVG descendant bounding boxes"
            );
        }
    }

    #[test]
    fn has_layout_caches_rearms_across_release_and_rebound() {
        let dom = diting_dom::parse_html(
            "<html><head><style>.a{color:red}</style></head><body><div id='d' class='a'>hi</div></body></html>",
        );
        let gs = JsState {
            layout_policy: crate::LayoutPolicy::OnDemand,
            ..Default::default()
        };
        let d = dom.query_selector("#d").unwrap().unwrap();
        let epoch = dom.layout_epoch();

        assert!(!gs.has_layout_caches());

        ensure_styles_needed(&gs, &dom, epoch, Some(d));
        assert!(gs.has_layout_caches());

        gs.release_layout_quiet();
        assert!(!gs.has_layout_caches());

        // Simulate a background timer triggering layout after the initial release.
        ensure_layout_run(&gs, &dom, epoch);
        assert!(gs.has_layout_caches());

        gs.release_layout_quiet();
        assert!(!gs.has_layout_caches());
    }

    #[test]
    fn sheet_rules_lease_preserves_base_rules_across_container_cascade() {
        let dom = diting_dom::parse_html(
            "<html><head><style>\
             .base { color: rgb(1, 2, 3); }\
             #c { container-type: inline-size; width: 300px; }\
             @container (min-width: 200px) { #in { color: rgb(9, 8, 7); } }\
             </style></head><body><div id='c'><div id='in' class='base'>x</div></div></body></html>",
        );
        let gs = JsState {
            layout_policy: crate::LayoutPolicy::OnDemand,
            ..Default::default()
        };
        let inner = dom.query_selector("#in").unwrap().unwrap();
        let epoch = dom.layout_epoch();

        ensure_layout_run(&gs, &dom, epoch);
        let base_len_after_first = gs
            .sheet_parse_cache
            .borrow()
            .as_ref()
            .expect("sheet_parse_cache restored")
            .1
            .0
            .len();
        assert_eq!(
            gs.layout_cache
                .borrow()
                .as_ref()
                .unwrap()
                .1
                .2
                .get(&inner)
                .and_then(|s| s.color),
            Some(diting_css::Color(9, 8, 7, 255))
        );

        // Second cascade after drop_layout must see the exact same base rule count (no leak).
        gs.drop_layout();
        ensure_layout_run(&gs, &dom, epoch);
        let base_len_after_second = gs
            .sheet_parse_cache
            .borrow()
            .as_ref()
            .expect("sheet_parse_cache restored")
            .1
            .0
            .len();
        assert_eq!(base_len_after_second, base_len_after_first);
        assert_eq!(
            gs.layout_cache
                .borrow()
                .as_ref()
                .unwrap()
                .1
                .2
                .get(&inner)
                .and_then(|s| s.color),
            Some(diting_css::Color(9, 8, 7, 255))
        );
    }

    #[test]
    fn per_sheet_parse_cache_reuses_large_link_sheets_and_preserves_layer_fallback() {
        // Build two >2KB external stylesheets: one using @layer + @property,
        // one with plain rules + @media + @keyframes.
        let mut ext_a = String::from(
            "@property --accent { syntax: '<color>'; inherits: true; initial-value: rgb(11, 22, 33); }\n\
             @layer base, theme;\n\
             @layer base { .card { color: rgb(1, 1, 1); } }\n\
             @layer theme { .card { color: var(--accent); } }\n",
        );
        for i in 0..80 {
            ext_a.push_str(&format!(
                ".ext-a-{i} {{ padding: {}px; margin: 1px; }}\n",
                i % 7
            ));
        }
        let mut ext_b = String::from(
            "@keyframes pulse { from { opacity: 0.2; } to { opacity: 1; } }\n\
             @media (min-width: 100px) { .wide { width: 200px; } }\n",
        );
        for i in 0..80 {
            ext_b.push_str(&format!(".ext-b-{i} {{ border-width: {}px; }}\n", i % 5));
        }
        assert!(ext_a.len() > 2048 && ext_b.len() > 2048);

        let dom = diting_dom::parse_html(
            "<html><head>\
             <link rel='stylesheet' href='https://example.test/a.css'>\
             <link rel='stylesheet' href='https://example.test/b.css'>\
             <style id='dyn'>.dyn { color: rgb(10, 20, 30); }</style>\
             </head><body>\
             <div id='c' class='card'>c</div>\
             <div id='w' class='wide'>w</div>\
             <div id='d' class='dyn'>d</div>\
             </body></html>",
        );
        let gs = JsState {
            layout_policy: crate::LayoutPolicy::OnDemand,
            ..Default::default()
        };
        gs.document.set_url("https://example.test/");
        {
            let mut ext = gs.ext_sheets.borrow_mut();
            ext.insert("https://example.test/a.css".to_string(), ext_a.clone());
            ext.insert("https://example.test/b.css".to_string(), ext_b.clone());
        }
        let dyn_style = dom.get_element_by_id("dyn").unwrap();
        let c_el = dom.get_element_by_id("c").unwrap();
        let d_el = dom.get_element_by_id("d").unwrap();

        // Run 1: cold parse populates per-sheet cache for both large <link> sheets.
        let (run1, _) = layout_run_all(&gs, &dom, LayoutMode::StyleOnly, None);
        assert_eq!(
            run1.2[&c_el].color,
            Some(diting_css::Color(11, 22, 33, 255))
        );
        assert_eq!(
            run1.2[&d_el].color,
            Some(diting_css::Color(10, 20, 30, 255))
        );

        // Run 2: CSS-in-JS edits the tiny <style> tag -> sheet_parse_cache misses,
        // but BOTH large external <link> sheets hit the per-sheet parse cache.
        gs.ext_sheets.borrow_mut().insert(
            format!("\u{0}style:{}", dyn_style.raw()),
            "\u{2}.dyn { color: rgb(40, 50, 60); }".to_string(),
        );
        let (run2, _) = layout_run_all(&gs, &dom, LayoutMode::StyleOnly, None);
        assert_eq!(
            sheet_cache::LAST_PIECE_CACHE_STATS.with(|c| c.get()),
            (2, 0),
            "both unchanged large <link> sheets must hit the per-sheet parse cache"
        );
        assert_eq!(
            run2.2[&c_el].color,
            Some(diting_css::Color(11, 22, 33, 255))
        );
        assert_eq!(
            run2.2[&d_el].color,
            Some(diting_css::Color(40, 50, 60, 255))
        );

        // Verify exact equivalence against multi-sheet `parse_stylesheet_pieces`
        // (preserving per-sheet `base_url` stamping for CSS `<url>` resolution).
        let (expected_rules, expected_kf, expected_containers) =
            diting_css::parse_stylesheet_pieces(
                &[
                    (ext_a.as_str(), Some("https://example.test/a.css")),
                    (ext_b.as_str(), Some("https://example.test/b.css")),
                    (".dyn { color: rgb(40, 50, 60); }", None),
                ],
                gs.viewport,
                gs.media_type,
                &gs.media_overrides,
            );
        {
            let guard = gs.sheet_parse_cache.borrow();
            let (_, parsed) = guard.as_ref().expect("sheet_parse_cache populated");
            assert_eq!(parsed.0, expected_rules);
            assert_eq!(parsed.1, expected_kf);
            assert_eq!(parsed.2, expected_containers);
        }

        // Run 3: adding `@layer` to the second sheet now merges per-piece
        // layer snapshots via `LayerMerger` while hitting `PIECE_CACHE` for
        // BOTH large `<link>` sheets, preserving exact cross-sheet cascade
        // order (`@layer theme` declared earlier in ext_a beats `@layer base`).
        gs.ext_sheets.borrow_mut().insert(
            format!("\u{0}style:{}", dyn_style.raw()),
            "\u{2}@layer base { .card { color: rgb(200, 0, 0); } }".to_string(),
        );
        let (run3, _) = layout_run_all(&gs, &dom, LayoutMode::StyleOnly, None);
        assert_eq!(
            sheet_cache::LAST_PIECE_CACHE_STATS.with(|c| c.get()),
            (2, 0),
            "multi-sheet @layer must hit per-sheet parse cache via LayerMerger"
        );
        assert_eq!(
            run3.2[&c_el].color,
            Some(diting_css::Color(11, 22, 33, 255)),
            "@layer theme from ext_a must still beat later @layer base rule"
        );

        // Run 4: multi-sheet `@property` also hits `PIECE_CACHE` via
        // `diting_css::props::merge_snapshots`, with later `@property` winning.
        gs.ext_sheets.borrow_mut().insert(
            format!("\u{0}style:{}", dyn_style.raw()),
            "\u{2}@property --multi-a { syntax: '<color>'; inherits: true; initial-value: rgb(1, 2, 3); }\n@layer base { .card { color: var(--multi-a); } }".to_string(),
        );
        let (run4, _) = layout_run_all(&gs, &dom, LayoutMode::StyleOnly, None);
        assert_eq!(
            sheet_cache::LAST_PIECE_CACHE_STATS.with(|c| c.get()),
            (2, 0),
            "multi-sheet @layer + @property must stay on per-sheet parse cache"
        );
        assert_eq!(
            run4.2[&c_el].color,
            Some(diting_css::Color(11, 22, 33, 255)),
            "@layer theme from ext_a must still beat @layer base after @property merge"
        );
    }

    #[test]
    fn geometry_only_reads_image_headers_without_rgba_and_lazy_paint_upgrades_pixels() {
        let mut rgba = Vec::with_capacity(24 * 12 * 4);
        for _ in 0..(24 * 12) {
            rgba.extend_from_slice(&[10, 120, 220, 255]);
        }
        let png_bytes = diting_layout::image::encode_png_rgba(24, 12, &rgba).expect("encode png");
        let dom = diting_dom::parse_html(
            "<html><body style='margin:0'><img id='pic' src='https://img.test/hero.png'></body></html>",
        );
        let gs = JsState {
            layout_policy: crate::LayoutPolicy::OnDemand,
            ..Default::default()
        };
        gs.document.set_url("https://img.test/");
        gs.image_bytes.borrow_mut().insert(
            "https://img.test/hero.png".to_string(),
            std::sync::Arc::new(png_bytes),
        );
        let pic = dom.get_element_by_id("pic").unwrap();
        let epoch = dom.layout_epoch();

        // GeometryOnly layout sizes <img> from header-only decode with 0 RGBA bytes cached.
        ensure_layout_run(&gs, &dom, epoch);
        assert_eq!(gs.solves.get(), 1);
        assert_eq!(
            gs.image_decode_cache.rgba_cached_bytes(),
            0,
            "GeometryOnly must not decode RGBA8 pixel buffers"
        );
        {
            let guard = gs.layout_cache.borrow();
            let (_, run) = guard.as_ref().expect("layout_cache");
            let r = run.0.get(&pic).copied().expect("img rect");
            assert!((r[2] - 24.0).abs() < 0.5 && (r[3] - 12.0).abs() < 0.5);
        }

        // Lazy paint upgrade hydrates real RGBA8 pixels and emits PaintItem::Image
        // without re-running Taffy solve.
        ensure_paint_layout_run(&gs, &dom, epoch);
        assert_eq!(gs.solves.get(), 1, "lazy upgrade must not re-solve Taffy");
        assert_eq!(gs.image_decode_cache.rgba_cached_bytes(), 24 * 12 * 4);
        {
            let guard = gs.layout_cache.borrow();
            let (_, run) = guard.as_ref().expect("layout_cache");
            let img_item = run.3.iter().find_map(|it| match it {
                diting_layout::PaintItem::Image { image, .. } => Some(image),
                _ => None,
            });
            let img = img_item.expect("paint upgrade must emit PaintItem::Image");
            assert_eq!((img.width, img.height), (24, 12));
            assert_eq!(&img.rgba[0..4], &[10, 120, 220, 255]);
        }

        gs.release_layout_quiet();
        assert!(gs.image_decode_cache.is_empty());
    }

    #[test]
    fn tier1_release_drops_rgba_pixels_while_keeping_dims_warm_and_rev_quiet() {
        let mut png_bytes = Vec::new();
        {
            let mut enc = diting_png::Encoder::new(&mut png_bytes, 24, 12);
            enc.set_color(diting_png::ColorType::Rgba);
            enc.set_depth(diting_png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            let mut pixels = Vec::with_capacity(24 * 12 * 4);
            for _ in 0..(24 * 12) {
                pixels.extend_from_slice(&[10, 120, 220, 255]);
            }
            writer.write_image_data(&pixels).unwrap();
        }
        let dom = diting_dom::parse_html(
            "<html><body><img id='pic' src='https://img.test/hero.png'></body></html>",
        );
        let gs = JsState {
            layout_policy: crate::LayoutPolicy::OnDemand,
            ..Default::default()
        };
        gs.document.set_url("https://img.test/");
        gs.image_bytes.borrow_mut().insert(
            "https://img.test/hero.png".to_string(),
            std::sync::Arc::new(png_bytes),
        );
        let pic = dom.get_element_by_id("pic").unwrap();
        let epoch = dom.layout_epoch();

        ensure_paint_layout_run(&gs, &dom, epoch);
        assert!(gs.image_decode_cache.has_rgba());
        assert_eq!(gs.image_decode_cache.rgba_cached_bytes(), 24 * 12 * 4);
        assert!(gs.has_layout_run_caches());
        let rev_before = gs.layout_rev.get();

        // Tier 1 drops decoded RGBA8 pixels and per-run layout caches without
        // bumping layout_rev or discarding lightweight dims / parsed sheets.
        gs.release_layout_run_quiet();
        assert_eq!(gs.layout_rev.get(), rev_before);
        assert!(!gs.image_decode_cache.has_rgba());
        assert_eq!(gs.image_decode_cache.rgba_cached_bytes(), 0);
        assert!(!gs.has_layout_run_caches());
        assert!(gs.has_layout_parse_caches());
        assert!(!gs.image_decode_cache.is_empty());

        // Subsequent GeometryOnly layout reuses dims without re-decoding RGBA8.
        ensure_layout_run(&gs, &dom, epoch);
        assert_eq!(gs.image_decode_cache.rgba_cached_bytes(), 0);
        {
            let guard = gs.layout_cache.borrow();
            let (_, run) = guard.as_ref().expect("layout_cache");
            let r = run.0.get(&pic).copied().expect("img rect");
            assert!((r[2] - 24.0).abs() < 0.5 && (r[3] - 12.0).abs() < 0.5);
        }

        // Tier 2 reclaims remaining dims and stylesheet parse caches.
        gs.release_layout_quiet();
        assert!(gs.image_decode_cache.is_empty());
        assert!(!gs.has_layout_caches());
    }

    #[test]
    fn paint_only_pseudo_state_flip_reuses_solved_geometry_without_taffy_resolve() {
        let dom = diting_dom::parse_html(
            "<html><head><style>\
             #btn { box-sizing: border-box; width: 120px; height: 40px; color: black; }\
             #btn:hover { color: red; background-color: yellow; }\
             #btn:focus { width: 200px; }\
             </style></head><body><button id='btn'>Go</button></body></html>",
        );
        let gs = JsState {
            layout_policy: crate::LayoutPolicy::OnDemand,
            ..Default::default()
        };
        let btn = dom.get_element_by_id("btn").unwrap();
        ensure_layout_run(&gs, &dom, dom.layout_epoch());
        assert_eq!(gs.solves.get(), 1);

        // Paint-only :hover bumps layout_epoch (re-cascades) without bumping
        // structure_epoch, so SolvedGeometry is reused with zero Taffy re-solve.
        let s0 = dom.structure_epoch();
        let e0 = dom.layout_epoch();
        dom.set_hovered_node(Some(btn));
        assert!(dom.layout_epoch() > e0);
        assert_eq!(dom.structure_epoch(), s0);
        ensure_layout_run(&gs, &dom, dom.layout_epoch());
        assert_eq!(
            gs.solves.get(),
            1,
            "paint-only :hover must reuse SolvedGeometry without re-solving Taffy"
        );

        // Layout-affecting :focus changes width (120px -> 200px), so
        // layout_identity mismatches and triggers a fresh Taffy solve.
        dom.set_focused_node(Some(btn));
        ensure_layout_run(&gs, &dom, dom.layout_epoch());
        assert_eq!(
            gs.solves.get(),
            2,
            "layout-changing :focus must invalidate geometry_cache via layout_identity"
        );
        let width = gs
            .layout_cache
            .borrow()
            .as_ref()
            .and_then(|(_, run)| run.0.get(&btn).map(|r| r[2]))
            .unwrap();
        assert!((width - 200.0).abs() < 0.5, "got width={width}");
    }

    #[test]
    fn band_frame_and_capture_do_not_panic_when_layout_clears_hidden_focus() {
        let dom = diting_dom::parse_html(
            "<html><head><style id='st'></style></head><body style='margin:0'>\
             <div id='ov' style='width:400px;height:200px;background:#111'>\
               <input id='inp' style='display:block;width:200px;height:40px' value='x'>\
             </div>\
             <div id='stage' style='width:100%;height:300px;background:#0f172a'>\
               <canvas id='cv'></canvas>\
             </div></body></html>",
        );
        let inp = dom.get_element_by_id("inp").unwrap();
        let ov = dom.get_element_by_id("ov").unwrap();
        let stage = dom.get_element_by_id("stage").unwrap();
        let gs = JsState {
            layout_policy: crate::LayoutPolicy::OnDemand,
            viewport: (400.0, 600.0),
            dom: Some(dom),
            ..Default::default()
        };
        {
            let dom_ref = gs.dom.as_ref().unwrap();
            dom_ref.set_focus_visible(Some(inp), true, Some(true));
            dom_ref.set_attribute_noted(ov, "style", "display:none");
        }
        // Previously panicked at layout_run.rs:747:22 (BorrowMutError) because
        // band_frame_inner held `gs.layout_cache.borrow()` across `sticky_shifts`
        // after `layout_run_all` bumped `dom.layout_epoch()` via `set_focus_visible`.
        let (frame, _) = crate::ops::band::band_frame(&gs, 0.0, 0.0, (400.0, 600.0))
            .expect("band_frame must succeed when hidden focus is cleared");
        assert_eq!((frame.width, frame.height), (400, 600));
        assert!(gs.dom.as_ref().unwrap().focused_node().is_none());

        // Repeat the exact same focus-clear path through capture_rgba and clientWidth.
        {
            let dom_ref = gs.dom.as_ref().unwrap();
            dom_ref.set_focus_visible(Some(inp), true, Some(true));
        }
        gs.drop_layout();
        let (cap, _) = crate::ops::band::capture_live_rgba(
            &gs,
            &crate::ops::band::LiveCaptureOptions {
                viewport: (400.0, 600.0),
                scroll: (0.0, 0.0),
                full_page: false,
                scale: 1.0,
                clip: None,
                selector: None,
                selector_all: false,
                root_bg_url: None,
                splice_scrollbars: true,
            },
        )
        .expect("capture_live_rgba must succeed when hidden focus is cleared");
        assert_eq!((cap.width, cap.height), (400, 600));

        {
            let dom_ref = gs.dom.as_ref().unwrap();
            dom_ref.set_focus_visible(Some(inp), true, Some(true));
        }
        gs.drop_layout();
        let dom_ref = gs.dom.as_ref().unwrap();
        let geom = crate::ops::dom_style::client_offset_geom_vals(&gs, dom_ref, Some(stage), "")
            .expect("client_offset_geom_vals must not return None after focus-clear");
        assert!(
            (geom[2] - 400.0).abs() < 1.0 && (geom[3] - 300.0).abs() < 1.0,
            "stage clientWidth/clientHeight mismatch: {geom:?}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn iframe_repeated_create_navigate_remove_reclaims_without_manual_gc() {
        let dom = diting_dom::parse_html(r#"<html><body><div id="slot"></div></body></html>"#);
        let mut rt = crate::runtime::JsRuntime::new();
        rt.set_dom(dom);
        rt.set_url("http://example.com/bench");
        let baseline_nodes = rt.with_dom(|d| d.len()).unwrap();

        let script = r##"(async () => {
            const slot = document.getElementById('slot');
            for (let iter = 0; iter < 12; iter++) {
                const f = document.createElement('iframe');
                f.style.width = '400px';
                f.style.height = '300px';
                slot.appendChild(f);
                await new Promise(resolve => {
                    f.onload = resolve;
                    f.srcdoc = '<!doctype html><head><style>.row{height:16px;color:#112233}</style></head><body><div id="wrap"></div><button id="btn">Go</button><script>'
                        + 'const w = document.getElementById("wrap");'
                        + 'for (let i = 0; i < 500; i++) {'
                        + '  const el = document.createElement("div");'
                        + '  el.className = "row";'
                        + '  el.id = "r" + i;'
                        + '  if (i < 10) el.textContent = "item-" + i;'
                        + '  if (i < 5) { const sr = el.attachShadow({ mode: "open" }); const sp = document.createElement("span"); sr.appendChild(sp); }'
                        + '  w.appendChild(el);'
                        + '}'
                        + 'const b = document.getElementById("btn");'
                        + 'if (window.btn !== b || document.getElementById("r199") !== w.children[199]) throw new Error("id lookup mismatch");'
                        + 'b.focus();'
                        + 'const rect = b.getBoundingClientRect();'
                        + 'if (!(rect.width > 0 && rect.height > 0)) throw new Error("bad rect");'
                        + '</script></body>';
                });
                f.remove();
            }
            return true;
        })()"##;

        let outcome = rt
            .evaluate_remote_outcome(
                script,
                true,
                true,
                30_000,
                None,
                crate::runtime::EvalInput::Forgiving,
            )
            .await
            .unwrap();
        assert!(
            outcome.exception.is_none(),
            "unexpected JS exception: {:?}",
            outcome.exception
        );
        assert_eq!(outcome.info.value, Some(serde_json::json!(true)));

        // Without ANY manual low_memory_notification() in the test, DOM-node-aware
        // iframe GC pressure must have reclaimed prior iterations (12 * ~520 = ~6.2k
        // nodes created, so staying well under ~2.2k proves continuous automatic reclamation).
        let live_nodes = rt.with_dom(|d| d.len()).unwrap();
        let live_shadows = rt.with_dom(|d| d.shadow_root_count()).unwrap();
        let live_ctxs = rt.live_iframe_context_count();
        assert_eq!(
            live_ctxs, 0,
            "all disposed iframe V8 contexts must be removed"
        );
        assert!(
            live_nodes < baseline_nodes + 2_200,
            "iframe DOM nodes leaked across 12 cycles without manual GC: baseline={baseline_nodes}, live={live_nodes}"
        );
        assert!(
            live_shadows <= 20,
            "iframe shadow roots leaked across 12 cycles without manual GC: live_shadows={live_shadows}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn iframe_geometry_cache_and_fast_get_element_by_id_preserve_exact_geometry() {
        let dom = diting_dom::parse_html(r#"<html><body><div id="host"></div></body></html>"#);
        let mut rt = crate::runtime::JsRuntime::new();
        rt.set_dom(dom);
        rt.set_url("http://example.com/iframe-geom");

        let script = r##"(async () => {
            const f = document.createElement('iframe');
            f.style.width = '500px';
            f.style.height = '400px';
            document.getElementById('host').appendChild(f);
            await new Promise(resolve => {
                f.onload = resolve;
                f.srcdoc = '<!doctype html><head><style>'
                    + 'body { margin: 0; }'
                    + '#box { width: 120px; height: 40px; color: rgb(1, 2, 3); }'
                    + '#box.paint { color: rgb(10, 20, 30); background-color: rgb(40, 50, 60); }'
                    + '#box.wide { width: 260px; height: 80px; }'
                    + '</style></head><body>'
                    + '<div id="box">hello</div>'
                    + '<div id="dup">first</div><div id="dup">second</div>'
                    + '</body>';
            });
            const idoc = f.contentDocument;
            const iwin = f.contentWindow;
            const box = idoc.getElementById('box');
            const dup = idoc.getElementById('dup');
            if (dup.textContent !== 'first') throw new Error('dup order wrong');
            if (iwin.box !== box) throw new Error('named access wrong');

            // 1. Initial geometry solve.
            const r1 = box.getBoundingClientRect();
            const c1 = iwin.getComputedStyle(box).color;

            // 2. Paint-only class flip: reuses cached SolvedGeometry while updating computed color.
            box.className = 'paint';
            const r2 = box.getBoundingClientRect();
            const c2 = iwin.getComputedStyle(box).color;

            // 3. Layout-changing class flip: invalidates SolvedGeometry via LayoutIdentity.
            box.className = 'paint wide';
            const r3 = box.getBoundingClientRect();

            // 4. Dynamic ID removal flips getElementById('dup') to second element.
            dup.removeAttribute('id');
            const dup2 = idoc.getElementById('dup');

            return {
                w1: r1.width, h1: r1.height, c1,
                w2: r2.width, h2: r2.height, c2,
                w3: r3.width, h3: r3.height,
                dup2Text: dup2 ? dup2.textContent : null,
            };
        })()"##;

        let outcome = rt
            .evaluate_remote_outcome(
                script,
                true,
                true,
                15_000,
                None,
                crate::runtime::EvalInput::Forgiving,
            )
            .await
            .unwrap();
        assert!(
            outcome.exception.is_none(),
            "unexpected JS exception: {:?}",
            outcome.exception
        );
        let v = outcome.info.value.expect("object result");
        assert_eq!(v["w1"], serde_json::json!(120));
        assert_eq!(v["h1"], serde_json::json!(40));
        assert_eq!(v["c1"], serde_json::json!("rgb(1, 2, 3)"));
        assert_eq!(v["w2"], serde_json::json!(120));
        assert_eq!(v["h2"], serde_json::json!(40));
        assert_eq!(v["c2"], serde_json::json!("rgb(10, 20, 30)"));
        assert_eq!(v["w3"], serde_json::json!(260));
        assert_eq!(v["h3"], serde_json::json!(80));
        assert_eq!(v["dup2Text"], serde_json::json!("second"));
    }
}
