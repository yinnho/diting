// 布局执行族：整树 layout run + iframe 视口 + 吸附/滚动器分类 + 墨迹范围 — split out of the god file (ratchet, #75).

#[cfg(feature = "screenshot")]
use std::collections::{HashMap, HashSet};

#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};
#[cfg(feature = "screenshot")]
use url::Url;

#[cfg(feature = "screenshot")]
use super::JsState;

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
struct ScopedCascadeRules {
    rules: Vec<diting_css::ParsedRule>,
    keyframes: diting_css::KeyframesMap,
    shadow_ranges: Vec<(usize, usize, Vec<NodeId>)>,
}

/// Run the full diting style + layout pipeline over the live DOM tree and
/// return every element's border-box rect, the paint order (see
/// `layout_dom_with_paint_order_and_images`) and the cascaded ComputedStyle
/// per element (for the `computed_style` op). Styles are re-collected each
/// run: attribute-level mutations (style/class writes) don't bump the tree
/// epoch, so memoizing computed styles alongside the rects would serve
/// stale geometry.
#[cfg(feature = "screenshot")]
pub(super) fn layout_run_all(gs: &JsState, dom: &DomTree, solve: bool) -> LayoutRun {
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
    let (css_key, light_css_key, css_bytes, shadow_groups, reg_props_snap, cached_or_css) = {
        enum CssPiece<'a> {
            Sheet {
                body: std::borrow::Cow<'a, str>,
                media: Option<String>,
            },
            Raw(&'a str),
        }

        fn push_sheet<'a>(
            pieces: &mut Vec<CssPiece<'a>>,
            css_bytes: &mut usize,
            body: std::borrow::Cow<'a, str>,
            media: Option<String>,
        ) {
            *css_bytes += body.len() + 1;
            if let Some(ref mq) = media {
                *css_bytes += mq.len() + 12;
            }
            pieces.push(CssPiece::Sheet { body, media });
        }

        let ext = gs.ext_sheets.borrow();
        let ext_map: &HashMap<String, String> = &ext;
        let mut pieces: Vec<CssPiece<'_>> = Vec::new();
        let mut css_bytes = 0usize;

        // Sheets join in DOCUMENT order (a comma query returns exactly that):
        // an earlier <link> loses equal-specificity ties to a later <style>,
        // like Chrome's cascade. External sheet bodies come from the
        // navigation-time fetch table (JsState::ext_sheets); a <link> whose
        // fetch failed (or was blocked) contributes nothing, matching a
        // browser that leaves the sheet empty rather than dropping the page's
        // other styling.
        //
        // Avoid eagerly concatenating multi-MB stylesheets on cache hits:
        // borrow external sheet slices directly from `ext_sheets`, hash the
        // slices incrementally against `sheet_parse_cache`, and materialize
        // the joined `String` only on a cache miss.
        if let Ok(els) = dom.query_selector_all("style, link") {
            let mut preferred_title: Option<String> = None;
            let mut doc_base: Option<Option<Url>> = None;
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
                                continue;
                            }
                        }
                        // A sheet edited through CSSOM (insertRule on style.sheet — how
                        // CSS-in-JS libraries style) overrides the element's text.
                        match edited {
                            Some(ed) => push_sheet(
                                &mut pieces,
                                &mut css_bytes,
                                std::borrow::Cow::Borrowed(ed),
                                media,
                            ),
                            None => {
                                let raw_css = dom.text_content(el);
                                let csp_ok = {
                                    let csp = gs.csp.borrow();
                                    csp.is_empty()
                                        || csp.allows_inline_style(&raw_css, nonce.as_deref())
                                };
                                if csp_ok {
                                    push_sheet(
                                        &mut pieces,
                                        &mut css_bytes,
                                        std::borrow::Cow::Owned(raw_css),
                                        media,
                                    );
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
                                    continue;
                                }
                            }
                        } else if is_alt && !explicitly_enabled {
                            continue;
                        }
                        if let Some(edited) = ext_map
                            .get(&format!("\u{0}link:{}", el.raw()))
                            .and_then(|v| v.strip_prefix('\u{2}'))
                        {
                            push_sheet(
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
                            push_sheet(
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
            pieces.push(CssPiece::Raw(adopted.as_str()));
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
        let css_content_hash = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for piece in &pieces {
                match piece {
                    CssPiece::Sheet { body, media } => {
                        if let Some(mq) = media {
                            h.write(b"@media ");
                            h.write(mq.as_bytes());
                            h.write(b" {\n");
                            h.write(body.as_bytes());
                            h.write(b"\n}\n");
                        } else {
                            h.write(body.as_bytes());
                            h.write(b"\n");
                        }
                    }
                    CssPiece::Raw(s) => h.write(s.as_bytes()),
                }
            }
            css_bytes.hash(&mut h);
            h.finish()
        };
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
        let cached: Option<super::state::ParsedSheets> = gs
            .sheet_parse_cache
            .borrow()
            .as_ref()
            .filter(|(k, _)| *k == light_css_key)
            .map(|(_, parsed)| parsed.clone());
        let cached_or_css = match cached {
            Some(parsed) => Ok(parsed),
            None => {
                let mut css = String::with_capacity(css_bytes);
                for piece in pieces {
                    match piece {
                        CssPiece::Sheet { body, media } => {
                            if let Some(mq) = media {
                                css.push_str("@media ");
                                css.push_str(&mq);
                                css.push_str(" {\n");
                                css.push_str(&body);
                                css.push_str("\n}\n");
                            } else {
                                css.push_str(&body);
                                css.push('\n');
                            }
                        }
                        CssPiece::Raw(s) => css.push_str(s),
                    }
                }
                Err(css)
            }
        };
        (
            css_key,
            light_css_key,
            css_bytes,
            shadow_groups,
            reg_props_snap,
            cached_or_css,
        )
    };
    let t_css = t0.elapsed();
    let cache_hit = cached_or_css.is_ok();
    let parsed = match cached_or_css {
        Ok(parsed) => {
            diting_css::props::restore_snapshot(&parsed.3);
            diting_css::props::sync_js_entries(&reg_props_snap);
            parsed
        }
        Err(css) => {
            diting_css::props::restore_snapshot(&diting_css::props::RegistrySnapshot::default());
            diting_css::props::sync_js_entries(&reg_props_snap);
            let (r, kf, c) = diting_css::parse_stylesheet_full(
                &css,
                (viewport_width, viewport_height),
                gs.media_type,
                &gs.media_overrides,
            );
            let snap = diting_css::props::registry_snapshot();
            let parsed = std::sync::Arc::new((r, kf, c, snap));
            *gs.sheet_parse_cache.borrow_mut() = Some((light_css_key, parsed.clone()));
            parsed
        }
    };
    let base_rules = &parsed.0;
    let keyframes = &parsed.1;
    let containers = &parsed.2;
    let t_parse = t0.elapsed();

    let mut scoped_rules: Option<ScopedCascadeRules> = None;
    let mut styles_map = if shadow_groups.is_empty() {
        diting_layout::compute_styles_timed(
            dom,
            base_rules,
            keyframes,
            gs.css_time,
            &gs.css_transitions.borrow(),
            (viewport_width, viewport_height),
            Some(css_key),
        )
    } else {
        let mut all_rules = base_rules.clone();
        let mut all_kf = keyframes.clone();
        let mut shadow_ranges: Vec<(usize, usize, Vec<NodeId>)> =
            Vec::with_capacity(shadow_groups.len());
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
            let start = all_rules.len();
            all_rules.extend(parsed_shadow.0.iter().cloned());
            let end = all_rules.len();
            if start < end {
                shadow_ranges.push((start, end, roots.clone()));
            }
            all_kf.extend(parsed_shadow.1.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        let out = diting_layout::compute_styles_shadow_scoped_cached(
            dom,
            &all_rules,
            &all_kf,
            gs.css_time,
            &gs.css_transitions.borrow(),
            &shadow_ranges,
            None,
            (viewport_width, viewport_height),
            Some(light_css_key),
        );
        scoped_rules = Some(ScopedCascadeRules {
            rules: all_rules,
            keyframes: all_kf,
            shadow_ranges,
        });
        out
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
    if solve
        && !containers.is_empty()
        && styles_map
            .values()
            .any(|cs| cs.container_type != diting_css::ContainerType::Normal)
        && diting_layout::container_rules_have_candidates(dom, &styles_map, containers)
    {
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
                        diting_layout::layout_solve(
                            dom,
                            &styles_map,
                            &fonts_probe,
                            viewport_width,
                            viewport_height,
                            network_bytes,
                            Some(doc_url.as_str()),
                        )
                    });
                let boxes = probe.dom_boxes();
                probe_solved = Some(probe);
                boxes
            }
        };
        let pre_container_len = scoped_rules
            .as_ref()
            .map_or(base_rules.len(), |s| s.rules.len());
        let plan = diting_layout::container_plan(
            dom,
            &styles_map,
            &probe_boxes,
            containers,
            pre_container_len,
        );
        if !plan.extra_rules.is_empty() {
            let mut scoped = scoped_rules.take().unwrap_or_else(|| ScopedCascadeRules {
                rules: base_rules.clone(),
                keyframes: keyframes.clone(),
                shadow_ranges: Vec::new(),
            });
            scoped.rules.extend(plan.extra_rules);
            styles_map = if scoped.shadow_ranges.is_empty() {
                diting_layout::compute_styles_gated(
                    dom,
                    &scoped.rules,
                    &scoped.keyframes,
                    gs.css_time,
                    &gs.css_transitions.borrow(),
                    pre_container_len,
                    &plan.gates,
                    (viewport_width, viewport_height),
                )
            } else {
                diting_layout::compute_styles_shadow_scoped(
                    dom,
                    &scoped.rules,
                    &scoped.keyframes,
                    gs.css_time,
                    &gs.css_transitions.borrow(),
                    &scoped.shadow_ranges,
                    Some((pre_container_len, &plan.gates)),
                    (viewport_width, viewport_height),
                )
            };
            *gs.attr_selector_names.borrow_mut() =
                Some(diting_css::collect_selector_attr_names(&scoped.rules));
            cached_ident = None;
            container_extended = true;
        }
    }
    if !container_extended {
        if let Some(ref scoped) = scoped_rules {
            *gs.attr_selector_names.borrow_mut() =
                Some(diting_css::collect_selector_attr_names(&scoped.rules));
        } else if !cache_hit || gs.attr_selector_names.borrow().is_none() {
            *gs.attr_selector_names.borrow_mut() =
                Some(diting_css::collect_selector_attr_names(base_rules));
        }
    }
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
            HashMap::new(),
            Vec::new(),
            styles_map,
            Vec::new(),
            HashMap::new(),
            Vec::new(),
            Vec::new(),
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
    let (rects, items, paint_order, local_geom, sticky_spans, scroller_spans) =
        super::fonts::with_doc_web_fonts(gs, dom, 0, || {
            if reuse {
                let guard = gs.geometry_cache.borrow();
                let (_, solved, _) = guard.as_ref().expect("freshness checked above");
                solved.annotate_styles(&mut styles_map);
                let canvases = gs.canvas_images.borrow();
                diting_layout::layout_collect_with_images(
                    dom,
                    &styles_map,
                    &fonts,
                    solved,
                    viewport_width,
                    Some(&canvases),
                )
            } else {
                let bytes_map = gs.image_bytes.borrow();
                let network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>> =
                    if bytes_map.is_empty() {
                        None
                    } else {
                        Some(&bytes_map)
                    };
                let doc_url = gs.document.url();
                let solved = match probe_solved.take() {
                    Some(probe) if !container_extended => probe,
                    _ => diting_layout::with_scrollbars_hidden(gs.scrollbars_hidden.get(), || {
                        diting_layout::layout_solve(
                            dom,
                            &styles_map,
                            &fonts,
                            viewport_width,
                            viewport_height,
                            network_bytes,
                            Some(doc_url.as_str()),
                        )
                    }),
                };
                drop(bytes_map);
                gs.solves.set(gs.solves.get() + 1);
                solved.annotate_styles(&mut styles_map);
                let canvases = gs.canvas_images.borrow();
                let run = diting_layout::layout_collect_with_images(
                    dom,
                    &styles_map,
                    &fonts,
                    &solved,
                    viewport_width,
                    Some(&canvases),
                );
                drop(canvases);
                *gs.geometry_cache.borrow_mut() = Some((epoch, solved, ident));
                run
            }
        });
    if trace {
        let t_layout = t0.elapsed();
        eprintln!(
            "[layout-trace] total={:?} solve={} css_collect={:?} css_parse={:?} compute_styles={:?} layout={:?} css_bytes={} rects={}",
            t_layout,
            solve_src,
            t_css,
            t_parse - t_css,
            t_styles - t_parse,
            t_layout - t_styles,
            css_bytes,
            rects.len(),
        );
    }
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
    let solve_start = std::time::Instant::now();
    let gap_since_prev = prev.map(|(t, _, _)| solve_start.saturating_duration_since(t));
    let run = layout_run_all(gs, dom, false);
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
    }
    gs.layout_burst_borrowed.set(false);
    *gs.style_cache.borrow_mut() = Some((epoch, run.2));
    gs.last_layout_solve_at
        .set(Some((std::time::Instant::now(), cooldown, burst_count)));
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
        let solve_start = std::time::Instant::now();
        let gap_since_prev = prev.map(|(t, _, _)| solve_start.saturating_duration_since(t));
        let run = layout_run_all(gs, dom, true);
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
        // Full `LayoutRun` already carries the cascaded `ComputedStyle` map
        // (`run.2`) and every reader checks `layout_cache` before falling back
        // to `style_cache` — drop any redundant style-only map so two full
        // `HashMap<NodeId, ComputedStyle>` copies never coexist.
        *gs.style_cache.borrow_mut() = None;
        gs.last_layout_solve_at
            .set(Some((std::time::Instant::now(), cooldown, burst_count)));
    }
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
                diting_layout::layout_solve_rooted(
                    dom,
                    &styles_map,
                    &fonts,
                    vw,
                    vh,
                    None,
                    None,
                    Some(root),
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
    let (_, (_, _, _, items, _, _, _)) = guard.as_ref().filter(|(e, _)| *e == epoch)?;
    Some(diting_layout::paint::text_ink_extent(items))
}

#[cfg(feature = "screenshot")]
fn collect_subdoc_css(gs: &JsState, dom: &DomTree, root: NodeId, base_url: &str) -> String {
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
    let mut run = layout_run_all(gs, dom, false);
    let mut hover_revealed = gs
        .sheet_parse_cache
        .borrow()
        .as_ref()
        .map(|(_, parsed)| super::hover_reveal::collect_hover_revealed_nodes(dom, &parsed.0, None))
        .unwrap_or_default();
    let layout_already_fresh = gs.layout_policy.uses_real_layout()
        && !gs.layout_burst_borrowed.get()
        && gs
            .layout_cache
            .borrow()
            .as_ref()
            .is_some_and(|(e, _)| *e == epoch);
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
}
