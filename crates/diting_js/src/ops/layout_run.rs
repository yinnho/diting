// 布局执行族：整树 layout run + iframe 视口 + 吸附/滚动器分类 + 墨迹范围 — split out of the god file (ratchet, #75).

#[cfg(feature = "screenshot")]
use std::collections::{HashMap, HashSet};

#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};
#[cfg(feature = "screenshot")]
use url::Url;

#[cfg(feature = "screenshot")]
use super::JsState;

pub(super) mod sheet_cache;

#[cfg(feature = "screenshot")]
pub(crate) use sheet_cache::clear_thread_piece_cache as clear_thread_sheet_piece_cache;

/// Compact deterministic digest of the paint-stripped cascade (element count +
/// two independent 64-bit hashes over sorted `(NodeId, layout_fields)`), stored
/// beside `SolvedGeometry` in `JsState::geometry_cache` without cloning every
/// element's `ComputedStyle`.
#[cfg(feature = "screenshot")]
pub(super) type LayoutIdentity = (usize, u64, u64);

#[cfg(feature = "screenshot")]
struct Fnv1aHasher(u64);

#[cfg(feature = "screenshot")]
impl Default for Fnv1aHasher {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

#[cfg(feature = "screenshot")]
impl std::hash::Hasher for Fnv1aHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

/// One style+layout run over the live tree (see [`JsState::layout_cache`]):
/// every element's border-box rect, the paint order, the cascaded
/// ComputedStyle per element, the flat paint-item list in paint order
/// (band paint's input — computed anyway, so caching it is free), and the
/// per-element LOCAL geometry pair (pre-map border box + total accumulated
/// map) backing the event-coordinate surface (`local_geom`/`event_offset`
/// ops, blitz #663 family).
#[cfg(feature = "screenshot")]
pub(crate) type LayoutRun = (
    HashMap<NodeId, [f32; 4]>,
    Vec<NodeId>,
    HashMap<NodeId, diting_css::ComputedStyle>,
    Vec<diting_layout::PaintItem>,
    HashMap<NodeId, ([f32; 4], [f32; 6])>,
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
fn upgrade_solved_images(gs: &JsState, solved: &mut diting_layout::SolvedGeometry) {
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
/// - `StyleOnly`: cascades styles without solving Taffy boxes or paint items.
/// - `GeometryOnly`: cascades + solves Taffy + collects rects/paint_order/
///   local_geom + bare-text ink extent WITHOUT building `Vec<PaintItem>` or
///   compiling SVGs.
/// - `WithPaint`: full geometry + `Vec<PaintItem>` + sticky/scroller spans
///   (used by `/screenshot` / `band.rs` / `text_geom`).
#[cfg(feature = "screenshot")]
pub(super) fn layout_run_all(
    gs: &JsState,
    dom: &DomTree,
    mode: LayoutMode,
) -> (LayoutRun, (f32, f32)) {
    let solve = mode != LayoutMode::StyleOnly;
    let collect_paint = mode == LayoutMode::WithPaint;
    // Debug knob (DITING_LAYOUT_TRACE=1): phase timings for a full
    // layout run. The interrupt-sampler evidence on the WeChat article pages
    // shows multi-second stretches with no V8 stack check — candidates are
    // the Rust phases below, each re-done from scratch on every epoch bump.
    let trace = std::env::var("DITING_LAYOUT_TRACE").is_ok();
    let t0 = std::time::Instant::now();
    // Same viewport the persona publishes to window.innerWidth/innerHeight,
    // so geometry agrees with what scripts read off `window` (and the ICB
    // has a definite size for fixed-box inset resolution — obscura#675).
    let (viewport_width, viewport_height) = gs.viewport;
    let env_sig = format!(
        "{:?}|{:?}|{:?}",
        gs.viewport, gs.media_type, gs.media_overrides
    );
    let (css_key, light_css_key, font_hint_key, css_bytes, shadow_groups, cache_hit, t_css, parsed) = {
        use std::hash::{Hash, Hasher};
        let ext = gs.ext_sheets.borrow();
        let ext_map: &HashMap<String, String> = &ext;
        let mut pieces: Vec<sheet_cache::CssPiece<'_>> = Vec::new();
        let mut css_bytes = 0usize;
        let mut font_meta_h = std::collections::hash_map::DefaultHasher::new();
        let mut font_hint_exact = true;

        // Sheets join in DOCUMENT order: an earlier <link> loses
        // equal-specificity ties to a later <style>, like Chrome's cascade.
        // External sheet bodies come from the navigation-time fetch table
        // (JsState::ext_sheets); a <link> whose fetch failed (or was blocked)
        // contributes nothing, matching a browser that leaves the sheet empty
        // rather than dropping the page's other styling.
        //
        // Avoid eagerly concatenating multi-MB stylesheets on cache hits:
        // borrow external sheet slices directly from `ext_sheets`, hash the
        // slices incrementally against `sheet_parse_cache`, and on a miss
        // reuse per-sheet cached parses for unchanged large bundles.
        let els = sheet_cache::collect_style_and_link_elements(dom);
        let mut doc_base: Option<Option<Url>> = None;
        if !els.is_empty() {
            let mut preferred_title: Option<String> = None;
            for el in els {
                let meta = dom.with_node(el, |n| {
                    let tag = n.as_element()?.local.to_ascii_lowercase();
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
                        n.get_attribute("nonce").map(|v| v.to_string()),
                        n.get_attribute("title")
                            .filter(|t| !t.is_empty())
                            .map(|t| t.to_string()),
                    ))
                });
                let Some((tag, rel, href, media, nonce, title)) = meta.flatten() else {
                    continue;
                };
                match &*tag {
                    "style" => {
                        let edited = ext_map
                            .get(&format!("\u{0}style:{}", el.raw()))
                            .and_then(|v| v.strip_prefix('\u{2}'));
                        if let Some(ref t) = title {
                            if preferred_title.is_none() {
                                preferred_title = Some(t.clone());
                            } else if preferred_title.as_deref() != Some(t.as_str())
                                && edited.is_none()
                            {
                                font_hint_exact = false;
                                continue;
                            }
                        }
                        // A sheet edited through CSSOM (insertRule on style.sheet — how
                        // CSS-in-JS libraries style) overrides the element's text.
                        match edited {
                            Some(ed) => {
                                el.raw().hash(&mut font_meta_h);
                                sheet_cache::push_sheet(
                                    &mut pieces,
                                    &mut css_bytes,
                                    std::borrow::Cow::Borrowed(ed),
                                    media,
                                );
                            }
                            None => {
                                let raw_css = dom.text_content(el);
                                let csp_ok = {
                                    let csp = gs.csp.borrow();
                                    csp.is_empty()
                                        || csp.allows_inline_style(&raw_css, nonce.as_deref())
                                };
                                if csp_ok {
                                    el.raw().hash(&mut font_meta_h);
                                    sheet_cache::push_sheet(
                                        &mut pieces,
                                        &mut css_bytes,
                                        std::borrow::Cow::Owned(raw_css),
                                        media,
                                    );
                                } else {
                                    font_hint_exact = false;
                                }
                            }
                        }
                    }
                    "link" => {
                        let has_sheet = rel
                            .as_deref()
                            .is_some_and(|r| r.split_ascii_whitespace().any(|t| t == "stylesheet"));
                        if !has_sheet {
                            continue;
                        }
                        let is_alt = rel
                            .as_deref()
                            .is_some_and(|r| r.split_ascii_whitespace().any(|t| t == "alternate"));
                        let explicitly_enabled = ext_map
                            .get(&format!("\u{0}link_en:{}", el.raw()))
                            .is_some_and(|v| v == "1");
                        if !is_alt && !explicitly_enabled {
                            if let Some(ref t) = title {
                                if preferred_title.is_none() {
                                    preferred_title = Some(t.clone());
                                } else if preferred_title.as_deref() != Some(t.as_str()) {
                                    font_hint_exact = false;
                                    continue;
                                }
                            }
                        } else if is_alt && !explicitly_enabled {
                            continue;
                        } else if is_alt {
                            font_hint_exact = false;
                        }
                        if let Some(edited) = ext_map
                            .get(&format!("\u{0}link:{}", el.raw()))
                            .and_then(|v| v.strip_prefix('\u{2}'))
                        {
                            font_hint_exact = false;
                            sheet_cache::push_sheet(
                                &mut pieces,
                                &mut css_bytes,
                                std::borrow::Cow::Borrowed(edited),
                                media,
                            );
                            continue;
                        }
                        let Some(href) = href.filter(|h| !h.is_empty()) else {
                            continue;
                        };
                        let base = doc_base
                            .get_or_insert_with(|| {
                                let doc_url = gs.document.url();
                                sheet_base_url(dom, &doc_url)
                            })
                            .as_ref();
                        let abs = base.and_then(|b| b.join(&href).ok()).map(|u| u.to_string());
                        let Some(abs) = abs else { continue };
                        if let Some(body) = ext_map.get(&abs) {
                            el.raw().hash(&mut font_meta_h);
                            abs.hash(&mut font_meta_h);
                            sheet_cache::push_sheet(
                                &mut pieces,
                                &mut css_bytes,
                                std::borrow::Cow::Borrowed(body.as_str()),
                                media,
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut adopted_shadow_by_host: HashMap<u32, String> = HashMap::new();
        if let Some(adopted) = ext_map.get("\u{0}adopted") {
            css_bytes += adopted.len();
            pieces.push(sheet_cache::CssPiece::Raw(adopted.as_str()));
        }
        for (k, v) in ext_map.iter() {
            if let Some(rest) = k.strip_prefix("\u{0}adopted_shadow:") {
                if let Ok(hnid) = rest.parse::<u32>() {
                    if !v.is_empty() {
                        adopted_shadow_by_host.insert(hnid, v.clone());
                    }
                }
            }
        }
        let shadow_groups = diting_layout::shadow_scoped_style_roots(dom, &adopted_shadow_by_host);
        let reg_props_snap = gs.registered_props.borrow().clone();

        // Hash the sheet slices once in exact concatenated byte order.
        let css_content_hash = sheet_cache::hash_css_pieces(&pieces, css_bytes);
        // Identity of the collected css bytes PLUS everything else that shapes
        // the parsed rules (media emulation re-filters @media arms with the
        // bytes unchanged, viewport re-folds vw/vh): unchanged key + tracked
        // DOM mutations lets the rule match sets sync incrementally instead of
        // re-matching the whole sheet (#111 — kissy's mount loop re-ran the
        // 17k-rule match six times in one React commit).
        let css_key = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            css_content_hash.hash(&mut hasher);
            css_bytes.hash(&mut hasher);
            shadow_groups.hash(&mut hasher);
            reg_props_snap.hash(&mut hasher);
            env_sig.hash(&mut hasher);
            hasher.finish()
        };
        let light_css_key = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            css_content_hash.hash(&mut hasher);
            css_bytes.hash(&mut hasher);
            reg_props_snap.hash(&mut hasher);
            env_sig.hash(&mut hasher);
            hasher.finish()
        };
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
                    &env_sig,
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

    let mut shadow_ranges: Vec<(usize, usize, Vec<NodeId>)> = Vec::new();
    let mut styles_map = if shadow_groups.is_empty() {
        let parsed_ref = lease.parsed.as_ref().expect("lease holds parsed sheets");
        diting_layout::compute_styles_timed(
            dom,
            &parsed_ref.0,
            &parsed_ref.1,
            gs.css_time,
            &gs.css_transitions.borrow(),
            (viewport_width, viewport_height),
            Some(css_key),
        )
    } else {
        shadow_ranges.reserve(shadow_groups.len());
        let inner = std::sync::Arc::make_mut(lease.parsed.as_mut().expect("lease holds sheets"));
        for (sheet_text, roots) in &shadow_groups {
            let skey = {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                sheet_text.hash(&mut h);
                env_sig.hash(&mut h);
                h.finish()
            };
            let parsed_shadow = {
                let hit = gs.shadow_sheet_parse_cache.borrow().get(&skey).cloned();
                match hit {
                    Some(cached) => cached,
                    None => {
                        let (s_rules, s_kf, _) = diting_css::parse_stylesheet_full(
                            sheet_text,
                            (viewport_width, viewport_height),
                            gs.media_type,
                            &gs.media_overrides,
                        );
                        let arc = std::sync::Arc::new((s_rules, s_kf));
                        let mut cache = gs.shadow_sheet_parse_cache.borrow_mut();
                        if cache.len() >= 256 {
                            cache.clear();
                        }
                        cache.insert(skey, arc.clone());
                        arc
                    }
                }
            };
            let start = inner.0.len();
            inner.0.extend(parsed_shadow.0.iter().cloned());
            let end = inner.0.len();
            if start < end {
                shadow_ranges.push((start, end, roots.clone()));
            }
            for (k, v) in parsed_shadow.1.iter() {
                let prev = inner.1.insert(k.clone(), v.clone());
                lease.kf_undo.push((k.clone(), prev));
            }
        }
        diting_layout::compute_styles_shadow_scoped_cached(
            dom,
            &inner.0,
            &inner.1,
            gs.css_time,
            &gs.css_transitions.borrow(),
            &shadow_ranges,
            None,
            (viewport_width, viewport_height),
            Some(css_key),
        )
    };
    let mut cached_ident = None;
    if solve {
        let pass1 = layout_identity(&styles_map);
        let epoch_now = dom.layout_epoch();
        let pass1_matches = gs
            .geometry_cache
            .borrow()
            .as_ref()
            .is_some_and(|(e, _, key)| *e == epoch_now && *key == pass1);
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
            Some((e, solved, _)) if *e == dom.layout_epoch() => solved.dom_boxes(),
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
            styles_map = if shadow_ranges.is_empty() {
                diting_layout::compute_styles_gated(
                    dom,
                    &inner.0,
                    &inner.1,
                    gs.css_time,
                    &gs.css_transitions.borrow(),
                    pre_container_len,
                    &plan.gates,
                    (viewport_width, viewport_height),
                )
            } else {
                diting_layout::compute_styles_shadow_scoped(
                    dom,
                    &inner.0,
                    &inner.1,
                    gs.css_time,
                    &gs.css_transitions.borrow(),
                    &shadow_ranges,
                    Some((pre_container_len, &plan.gates)),
                    (viewport_width, viewport_height),
                )
            };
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
    for a in styles_map.values().filter_map(|cs| cs.animation.as_ref()) {
        if a.iterations.is_finite() {
            css_extent = css_extent.max((a.delay + a.duration * a.iterations) as f64);
        } else {
            endless_cycle = endless_cycle.max((a.delay + a.duration) as f64);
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
                HashMap::new(),
                Vec::new(),
                styles_map,
                Vec::new(),
                HashMap::new(),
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
    let epoch = dom.layout_epoch();
    let ident = cached_ident.unwrap_or_else(|| layout_identity(&styles_map));
    let reuse = gs
        .geometry_cache
        .borrow()
        .as_ref()
        .is_some_and(|(e, _, key)| *e == epoch && *key == ident);
    let solve_src = if reuse { "cached" } else { "full" };
    gs.web_fonts
        .borrow_mut()
        .record_doc0_hint(epoch, gs.layout_rev.get(), font_hint_key);
    let ((rects, items, paint_order, local_geom, sticky_spans, scroller_spans), ink_extent) =
        super::fonts::with_doc_web_fonts_keyed(gs, dom, 0, font_hint_key, || {
            let collect_from =
                |solved: &diting_layout::SolvedGeometry,
                 styles: &HashMap<NodeId, diting_css::ComputedStyle>| {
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
                solved.annotate_styles(&mut styles_map);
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
                solved.annotate_styles(&mut styles_map);
                let out = collect_from(&solved, &styles_map);
                *gs.geometry_cache.borrow_mut() = Some((epoch, solved, ident));
                out
            }
        });
    if trace {
        let t_layout = t0.elapsed();
        eprintln!(
            "[layout-trace] total={:?} solve={} paint={} css_collect={:?} css_parse={:?} compute_styles={:?} layout={:?} css_bytes={} rects={}",
            t_layout,
            solve_src,
            collect_paint,
            t_css,
            t_parse - t_css,
            t_styles - t_parse,
            t_layout - t_styles,
            css_bytes,
            rects.len(),
        );
    }
    (
        (
            rects
                .into_iter()
                .map(|(id, r)| (id, [r.x, r.y, r.width, r.height]))
                .collect(),
            paint_order,
            styles_map,
            items,
            local_geom
                .into_iter()
                .map(|(id, (r, m))| (id, ([r.x, r.y, r.width, r.height], m)))
                .collect(),
            sticky_spans,
            scroller_spans,
        ),
        ink_extent,
    )
}

/// Deterministic 128-bit digest of the paint-stripped cascade, sorted by node
/// id. Two of these compare equal when a class flip cannot move boxes. Stored
/// beside the solve (24 bytes total) so the next run decides without cloning
/// every element's `ComputedStyle`.
#[cfg(feature = "screenshot")]
fn layout_identity(styles: &HashMap<NodeId, diting_css::ComputedStyle>) -> LayoutIdentity {
    use std::hash::{Hash, Hasher};
    let mut entries: Vec<(u32, &diting_css::ComputedStyle)> =
        styles.iter().map(|(id, style)| (id.0, style)).collect();
    entries.sort_unstable_by_key(|(id, _)| *id);
    let mut h1 = std::collections::hash_map::DefaultHasher::new();
    let mut h2 = Fnv1aHasher::default();
    entries.len().hash(&mut h1);
    entries.len().hash(&mut h2);
    for (id, style) in &entries {
        id.hash(&mut h1);
        style.hash_layout_fields(&mut h1);
        id.hash(&mut h2);
        style.hash_layout_fields(&mut h2);
    }
    (entries.len(), h1.finish(), h2.finish())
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
pub(crate) fn ensure_layout_run(gs: &JsState, dom: &DomTree, epoch: u64) {
    ensure_layout_run_needed(gs, dom, epoch, None);
}

#[cfg(feature = "screenshot")]
pub(crate) fn ensure_styles_needed(
    gs: &JsState,
    dom: &DomTree,
    epoch: u64,
    needed_style: Option<NodeId>,
) {
    const LAYOUT_BURST_FREEZE_NODES: usize = 600;
    const LAYOUT_BURST_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);
    const LAYOUT_BURST_THRESHOLD: u32 = 2;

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
            return;
        }
    }
    let style_fresh = gs.style_cache.borrow().as_ref().is_some_and(|(e, styles)| {
        *e == epoch
            && needed_style.is_none_or(|nid| styles.contains_key(&nid))
            && !(gs.layout_burst_borrowed.get() && !in_cooldown)
    });
    if style_fresh {
        return;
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
                return;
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
        *gs.layout_cache.borrow_mut() = None;
        gs.layout_paint_ready.set(false);
        gs.layout_text_ink_extent.set((0.0, 0.0));
    }
    let solve_start = std::time::Instant::now();
    let gap_since_prev = prev.map(|(t, _, _)| solve_start.saturating_duration_since(t));
    let (run, _) = layout_run_all(gs, dom, LayoutMode::StyleOnly);
    let solve_elapsed = solve_start.elapsed();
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
    if !real_layout {
        gs.mock_cascade_done.set(true);
        gs.last_layout_solve_at
            .set(Some((std::time::Instant::now(), cooldown, burst_count)));
    }
    gs.layout_burst_borrowed.set(false);
    *gs.style_cache.borrow_mut() = Some((epoch, run.2));
}

#[cfg(feature = "screenshot")]
pub(crate) fn ensure_layout_run_needed(
    gs: &JsState,
    dom: &DomTree,
    epoch: u64,
    needed_style: Option<NodeId>,
) {
    const LAYOUT_BURST_FREEZE_NODES: usize = 600;
    const LAYOUT_BURST_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);
    const LAYOUT_BURST_THRESHOLD: u32 = 2;
    if !gs.layout_policy.uses_real_layout() {
        ensure_styles_needed(gs, dom, epoch, needed_style);
        return;
    }
    let prev = gs.last_layout_solve_at.get();
    let in_cooldown = dom.len() > LAYOUT_BURST_FREEZE_NODES
        && prev.is_some_and(|(t, cooldown, _)| t.elapsed() < cooldown);
    let epoch_matches = gs.layout_cache.borrow().as_ref().map(|(e, _)| *e == epoch) == Some(true);
    let stale = !epoch_matches || (gs.layout_burst_borrowed.get() && !in_cooldown);
    if stale {
        // Adaptive burst throttle on large trees under OnDemand layout:
        // virtual-DOM table libraries and SPA boot lifecycles insert nodes in a
        // tight loop and read `offsetHeight`/`clientHeight` after each write.
        // Cooldown scales with the previous solve cost (8x, clamped to
        // 80ms..1200ms). Any run re-stamped during cooldown sets
        // `layout_burst_borrowed`, so the first read after cooldown expires
        // re-solves fresh against the settled DOM rather than keeping the
        // pre-mutation boxes forever. Small documents (<= 600 nodes, including
        // all unit/WPT tests) always solve per epoch.
        if in_cooldown {
            let taken = gs.layout_cache.borrow_mut().take();
            if let Some((_, run)) = taken {
                gs.layout_burst_borrowed.set(true);
                *gs.layout_cache.borrow_mut() = Some((epoch, run));
                *gs.style_cache.borrow_mut() = None;
                return;
            }
        }
        // Drop stale layout/style caches (and any epoch-stale geometry cache)
        // BEFORE running `layout_run_all` to eliminate 2x rebuild peak memory.
        *gs.layout_cache.borrow_mut() = None;
        gs.layout_paint_ready.set(false);
        gs.layout_text_ink_extent.set((0.0, 0.0));
        *gs.style_cache.borrow_mut() = None;
        if gs
            .geometry_cache
            .borrow()
            .as_ref()
            .is_some_and(|(e, _, _)| *e != epoch)
        {
            *gs.geometry_cache.borrow_mut() = None;
        }
        let solve_start = std::time::Instant::now();
        let gap_since_prev = prev.map(|(t, _, _)| solve_start.saturating_duration_since(t));
        let (run, ink) = layout_run_all(gs, dom, LayoutMode::GeometryOnly);
        let solve_elapsed = solve_start.elapsed();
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
        gs.layout_burst_borrowed.set(false);
        *gs.layout_cache.borrow_mut() = Some((epoch, run));
        gs.layout_paint_ready.set(false);
        gs.layout_text_ink_extent.set(ink);
        // Full `LayoutRun` already carries the cascaded `ComputedStyle` map
        // (`run.2`) and every reader checks `layout_cache` before falling back
        // to `style_cache` — drop any redundant style-only map so two full
        // `HashMap<NodeId, ComputedStyle>` copies never coexist.
        *gs.style_cache.borrow_mut() = None;
        gs.last_layout_solve_at
            .set(Some((std::time::Instant::now(), cooldown, burst_count)));
    }
}

/// Ensure `gs.layout_cache` carries full paint items (`Vec<PaintItem>`, sticky
/// & scroller spans, and compiled SVG render ops) for `epoch`.
///
/// When geometry-only layout already solved `epoch`, this lazily collects paint
/// items directly against the cached `geometry_cache` without re-cascading or
/// re-solving Taffy. Used ONLY by paint/raster/text-geom consumers (`/screenshot`,
/// `band.rs`, `text_geom.rs`, and SVG-descendant geometry fallback).
#[cfg(feature = "screenshot")]
pub(crate) fn ensure_paint_layout_run(gs: &JsState, dom: &DomTree, epoch: u64) {
    if !gs.layout_policy.uses_real_layout() {
        ensure_styles_needed(gs, dom, epoch, None);
        return;
    }
    let epoch_matches = gs.layout_cache.borrow().as_ref().map(|(e, _)| *e == epoch) == Some(true);
    let fresh = epoch_matches && !gs.layout_burst_borrowed.get();
    if fresh && gs.layout_paint_ready.get() {
        return;
    }
    // Lazy upgrade: geometry-only layout already ran for `epoch` and
    // `geometry_cache` holds the live `SolvedGeometry` — collect paint items
    // on demand without re-cascading or re-solving.
    let geom_fresh = gs
        .geometry_cache
        .borrow()
        .as_ref()
        .is_some_and(|(e, _, _)| *e == epoch);
    if fresh && geom_fresh {
        let taken = gs.layout_cache.borrow_mut().take();
        if let Some((e, (_, _, styles_map, _, _, _, _))) = taken {
            let fonts = diting_layout::diting_fonts::font_book();
            let (viewport_width, _) = gs.viewport;
            let font_hint = gs
                .web_fonts
                .borrow()
                .doc0_hint_for(epoch, gs.layout_rev.get());
            let (rects, items, paint_order, local_geom, sticky_spans, scroller_spans) =
                super::fonts::with_doc_web_fonts_keyed(gs, dom, 0, font_hint, || {
                    {
                        let mut guard = gs.geometry_cache.borrow_mut();
                        let (_, solved, _) = guard.as_mut().expect("freshness checked above");
                        upgrade_solved_images(gs, solved);
                    }
                    let guard = gs.geometry_cache.borrow();
                    let (_, solved, _) = guard.as_ref().expect("freshness checked above");
                    let canvases = gs.canvas_images.borrow();
                    diting_layout::layout_collect_with_images(
                        dom,
                        &styles_map,
                        &fonts,
                        solved,
                        viewport_width,
                        Some(&canvases),
                    )
                });
            let ink = diting_layout::paint::text_ink_extent(&items);
            let upgraded: LayoutRun = (
                rects
                    .into_iter()
                    .map(|(id, r)| (id, [r.x, r.y, r.width, r.height]))
                    .collect(),
                paint_order,
                styles_map,
                items,
                local_geom
                    .into_iter()
                    .map(|(id, (r, m))| (id, ([r.x, r.y, r.width, r.height], m)))
                    .collect(),
                sticky_spans,
                scroller_spans,
            );
            *gs.layout_cache.borrow_mut() = Some((e, upgraded));
            gs.layout_paint_ready.set(true);
            gs.layout_text_ink_extent.set(ink);
            return;
        }
    }
    // Full paint-enabled solve + collect; drop stale caches first.
    *gs.layout_cache.borrow_mut() = None;
    gs.layout_paint_ready.set(false);
    gs.layout_text_ink_extent.set((0.0, 0.0));
    *gs.style_cache.borrow_mut() = None;
    if !geom_fresh {
        *gs.geometry_cache.borrow_mut() = None;
    }
    let (run, ink) = layout_run_all(gs, dom, LayoutMode::WithPaint);
    gs.layout_burst_borrowed.set(false);
    *gs.layout_cache.borrow_mut() = Some((epoch, run));
    gs.layout_paint_ready.set(true);
    gs.layout_text_ink_extent.set(ink);
    *gs.style_cache.borrow_mut() = None;
    gs.last_layout_solve_at.set(Some((
        std::time::Instant::now(),
        std::time::Duration::ZERO,
        1,
    )));
}

/// Parse the "w,h" viewport the JS side measured for the iframe element on
/// the host page (arg2 of the iframe layout ops). Anything unparseable or
/// non-positive falls back to the CSS default replaced box 300x150 — the
/// same box the fabricated `_IframeWindow` publishes before layout exists.
#[cfg(feature = "screenshot")]
pub(crate) fn parse_iframe_viewport(arg2: &str) -> (f32, f32) {
    let mut it = arg2.split(',');
    let w = it.next().and_then(|s| s.parse::<f32>().ok());
    let h = it.next().and_then(|s| s.parse::<f32>().ok());
    match (w, h) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => (w, h),
        _ => (300.0, 150.0),
    }
}

/// One style+layout run over an ORPHAN SUBTREE — a fabricated iframe
/// document (obscura #976 family), memoized per (epoch, root, viewport) in
/// [`JsState::iframe_layout_cache`]. The sub-run anchors to the iframe
/// element's laid-out size on the host page (the iframe's own viewport, per
/// Chrome's gBCR semantics — the JS side passes it through arg2; the 300x150
/// default box stands when the host layout has no box for the element) and
/// never touches the main page's layout caches. Inline <style> sheets only
/// (v1 boundary): external <link> sheets inside a fabricated iframe doc
/// would need the navigation-time fetch cascade the main document owns.
#[cfg(feature = "screenshot")]
pub(crate) fn iframe_layout_run(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
) -> std::rc::Rc<LayoutRun> {
    let epoch = dom.epoch();
    let (vwb, vhb) = (vw.to_bits(), vh.to_bits());
    if let Some(hit) = gs
        .iframe_layout_cache
        .borrow()
        .as_ref()
        .and_then(|(e, r, cw, ch, run)| {
            (*e == epoch && *r == root && *cw == vwb && *ch == vhb).then(|| std::rc::Rc::clone(run))
        })
    {
        return hit;
    }
    // Clear stale iframe layout run before rebuilding to avoid 2x peak.
    *gs.iframe_layout_cache.borrow_mut() = None;
    let mut css = String::new();
    let mut stack = dom.children(root);
    while let Some(cur) = stack.pop() {
        stack.extend(dom.children(cur));
        let is_style = dom
            .with_node(cur, |n| {
                n.as_element()
                    .map(|e| *e.local.to_ascii_lowercase() == *"style")
            })
            .flatten()
            .unwrap_or(false);
        if is_style {
            css.push_str(&dom.text_content(cur));
            css.push('\n');
        }
    }
    let saved_props = diting_css::props::registry_snapshot();
    diting_css::props::restore_snapshot(&diting_css::props::RegistrySnapshot::default());
    let (rules, keyframes) =
        diting_css::parse_stylesheet_timed_with(&css, (vw, vh), gs.media_type, &gs.media_overrides);
    let mut styles_map = diting_layout::compute_styles_timed_within(
        dom,
        &rules,
        &keyframes,
        None,
        root,
        // Transitions are registered against main-document node ids; the
        // subtree id space here is separate, so the empty slice stands.
        &[],
        (vw, vh),
    );
    // Resolve iframe `@property` initial values against the iframe viewport
    // before restoring the main document's property registry.
    for cs in styles_map.values_mut() {
        let fctx = diting_css::FontCtx {
            own: cs.font_size.unwrap_or(16.0),
            root: 16.0,
            viewport_w: vw,
            viewport_h: vh,
        };
        let miss = diting_css::props::missing_initials_with_fonts(&cs.custom, &fctx);
        if !miss.is_empty() {
            cs.custom.extend(miss);
        }
    }
    diting_css::props::restore_snapshot(&saved_props);
    let fonts = diting_layout::diting_fonts::font_book();
    let (rects, items, paint_order, local_geom, sticky_spans, scroller_spans) =
        super::fonts::with_doc_web_fonts(gs, dom, root.raw(), || {
            let solved = diting_layout::with_scrollbars_hidden(gs.scrollbars_hidden.get(), || {
                diting_layout::layout_solve_rooted_with_cache(
                    dom,
                    &styles_map,
                    &fonts,
                    vw,
                    vh,
                    None,
                    None,
                    Some(root),
                    Some(&gs.image_decode_cache),
                    diting_layout::ImageDecodeMode::FullRgba,
                )
            });
            solved.annotate_styles(&mut styles_map);
            let canvases = gs.canvas_images.borrow();
            let res = diting_layout::layout_collect_with_images(
                dom,
                &styles_map,
                &fonts,
                &solved,
                vw,
                Some(&canvases),
            );
            drop(canvases);
            res
        });
    let run = std::rc::Rc::new((
        rects
            .into_iter()
            .map(|(id, r)| (id, [r.x, r.y, r.width, r.height]))
            .collect(),
        paint_order,
        styles_map,
        items,
        local_geom
            .into_iter()
            .map(|(id, (r, m))| (id, ([r.x, r.y, r.width, r.height], m)))
            .collect(),
        sticky_spans,
        scroller_spans,
    ));
    *gs.iframe_layout_cache.borrow_mut() = Some((epoch, root, vwb, vhb, std::rc::Rc::clone(&run)));
    run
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
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let guard = gs.layout_cache.borrow();
    let _ = guard.as_ref().filter(|(e, _)| *e == epoch)?;
    Some(gs.layout_text_ink_extent.get())
}

#[cfg(feature = "screenshot")]
fn collect_subdoc_css(gs: &JsState, dom: &DomTree, root: NodeId, base_url: &str) -> String {
    // Clear stale iframe layout run before rebuilding to avoid 2x peak.
    *gs.iframe_layout_cache.borrow_mut() = None;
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
    f: impl FnOnce(&HashMap<NodeId, diting_css::ComputedStyle>, &HashSet<NodeId>) -> R,
) -> Option<R> {
    // Markdown visibility projection only reads `ComputedStyle` (never Taffy
    // rects, Swash glyph shaping, or paint display lists), and MUST run a
    // fresh CSS cascade (`solve = false`) rather than reading `layout_cache`
    // or `style_cache`: both caches re-stamp stale maps under burst/mock
    // freezes (`LAYOUT_BURST_FREEZE` / `MOCK_CASCADE_FREEZE`), which would
    // hide containers revealed during SPA hydration.
    let epoch = dom.layout_epoch();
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
    let (mut run, _) = layout_run_all(gs, dom, LayoutMode::StyleOnly);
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
        let sub_styles = diting_layout::compute_styles_timed_within(
            dom,
            &rules,
            &keyframes,
            gs.css_time,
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
        let (run1, _) = layout_run_all(&gs, &dom, LayoutMode::StyleOnly);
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
        let (run2, _) = layout_run_all(&gs, &dom, LayoutMode::StyleOnly);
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

        // Verify exact equivalence against concatenated parse_stylesheet_full.
        let combined = format!("{ext_a}\n{ext_b}\n.dyn {{ color: rgb(40, 50, 60); }}\n");
        let (expected_rules, expected_kf, expected_containers) = diting_css::parse_stylesheet_full(
            &combined,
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

        // Run 3: adding `@layer` to the second sheet triggers conservative fallback
        // to concatenated parse so cross-sheet layer order stays exact (`base`
        // loses to `theme` declared earlier in ext_a).
        gs.ext_sheets.borrow_mut().insert(
            format!("\u{0}style:{}", dyn_style.raw()),
            "\u{2}@layer base { .card { color: rgb(200, 0, 0); } }".to_string(),
        );
        let (run3, _) = layout_run_all(&gs, &dom, LayoutMode::StyleOnly);
        assert_eq!(
            sheet_cache::LAST_PIECE_CACHE_STATS.with(|c| c.get()),
            (0, 0),
            "multi-sheet @layer must fall back to concatenated parsing"
        );
        assert_eq!(
            run3.2[&c_el].color,
            Some(diting_css::Color(11, 22, 33, 255)),
            "@layer theme from ext_a must still beat later @layer base rule"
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
}
