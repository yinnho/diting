//! Direct custom-property lookup, registered `@property` introspection, and
//! observer geometry stamp helpers split out of [`super::dom_style`].

#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};

use super::JsState;
#[cfg(feature = "screenshot")]
use super::layout_run::{cached_iframe_layout_run, iframe_styles_only, parse_iframe_viewport_opts};

#[cfg(feature = "screenshot")]
fn parse_custom_arg2(arg2: &str) -> (u8, Option<&str>) {
    let rest = arg2.strip_suffix("|style_only").unwrap_or(arg2);
    let (pseudo_raw, vp_override) = match rest.split_once("|vp=") {
        Some((p, vp)) => (p, Some(vp)),
        None => (rest, None),
    };
    let pseudo_kind = match pseudo_raw.trim().to_ascii_lowercase().as_str() {
        "" => 0u8,
        "::before" | ":before" => 1,
        "::after" | ":after" => 2,
        _ => 3,
    };
    (pseudo_kind, vp_override)
}

#[cfg(feature = "screenshot")]
fn with_style_for_custom_direct<R>(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    vp_override: Option<&str>,
    f: impl Fn(&diting_css::ComputedStyle, (f32, f32), bool) -> R,
) -> Option<R> {
    let mut tree_root = nid;
    while let Some(p) = dom.get_node(tree_root).and_then(|n| n.parent) {
        tree_root = p;
    }
    let is_iframe = vp_override.is_some() && !dom.is_connected(nid) && tree_root != dom.document();
    if is_iframe {
        let (vw, vh, no_scroll) = vp_override
            .map(parse_iframe_viewport_opts)
            .unwrap_or((300.0, 150.0, false));
        if let Some(run) = cached_iframe_layout_run(gs, dom, tree_root, vw, vh, no_scroll) {
            let style = run.2.get(&nid)?;
            return Some(f(style, (vw, vh), true));
        }
        let styles = iframe_styles_only(gs, dom, tree_root, vw, vh);
        let style = styles.get(&nid)?;
        return Some(f(style, (vw, vh), true));
    }
    let epoch = dom.layout_epoch();
    super::layout_run::ensure_styles_needed(gs, dom, epoch, Some(nid));
    let vp = gs.viewport;
    let layout_hit = {
        let lg = gs.layout_cache.borrow();
        lg.as_ref()
            .filter(|(e, _)| *e == epoch)
            .and_then(|(_, run)| run.2.get(&nid).map(|s| f(s, vp, false)))
    };
    if layout_hit.is_some() {
        return layout_hit;
    }
    let sg = gs.style_cache.borrow();
    sg.as_ref()
        .filter(|(e, _)| *e == epoch)
        .and_then(|(_, styles)| styles.get(&nid).map(|s| f(s, vp, false)))
}

#[cfg(feature = "screenshot")]
fn custom_font_ctx(
    s: &diting_css::ComputedStyle,
    fs: Option<f32>,
    vp: (f32, f32),
) -> diting_css::FontCtx {
    let z = if s.zoom_accum.is_finite() && s.zoom_accum > 0.0 {
        s.zoom_accum
    } else {
        1.0
    };
    let inv_z = if (z - 1.0).abs() > 1e-6 { 1.0 / z } else { 1.0 };
    diting_css::FontCtx {
        own: fs.map_or(16.0, |v| v * inv_z),
        root: 16.0,
        viewport_w: vp.0,
        viewport_h: vp.1,
    }
}

#[cfg(feature = "screenshot")]
pub(super) fn lookup_registered_initial(
    gs: &JsState,
    prop: &str,
    fctx: &diting_css::FontCtx,
) -> String {
    {
        let reg_guard = gs.registered_props.borrow();
        if let Some((_, syn, inh, init)) = reg_guard.iter().rfind(|e| e.0 == prop) {
            return diting_css::props::initial_for_js_entry(syn, *inh, init.as_deref(), fctx)
                .unwrap_or_default();
        }
    }
    let eff_guard = gs.effective_props_snap.borrow();
    let sheet_guard = gs.sheet_parse_cache.borrow();
    let sheet_snap = eff_guard
        .as_ref()
        .or_else(|| sheet_guard.as_ref().map(|(_, p)| &p.3));
    sheet_snap
        .and_then(|snap| snap.initial_with_fonts(prop, fctx))
        .unwrap_or_default()
}

#[cfg(feature = "screenshot")]
pub(super) fn dom_custom_prop_for_impl(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    arg2: &str,
    prop: &str,
) -> String {
    if !prop.starts_with("--") || !dom.has_node(nid) {
        return String::new();
    }
    let (pseudo_kind, vp_override) = parse_custom_arg2(arg2);
    with_style_for_custom_direct(gs, dom, nid, vp_override, |s, vp, is_iframe| {
        let (custom, fs) = match pseudo_kind {
            1 => s
                .pseudos
                .as_ref()
                .and_then(|p| p.before.as_ref())
                .map_or((None, None), |ps| (Some(&ps.custom), ps.font_size)),
            2 => s
                .pseudos
                .as_ref()
                .and_then(|p| p.after.as_ref())
                .map_or((None, None), |ps| (Some(&ps.custom), ps.font_size)),
            0 => (Some(&s.custom), s.font_size),
            _ => (None, None),
        };
        if let Some(v) = custom.and_then(|c| c.get(prop)) {
            return v.clone();
        }
        if is_iframe {
            return String::new();
        }
        let fctx = custom_font_ctx(s, fs, vp);
        lookup_registered_initial(gs, prop, &fctx)
    })
    .unwrap_or_default()
}

#[cfg(feature = "screenshot")]
pub(super) fn dom_custom_props_all_for_impl(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    arg2: &str,
) -> Vec<(String, String)> {
    if !dom.has_node(nid) {
        return Vec::new();
    }
    if arg2 == "|reg_only" {
        ensure_sheet_props_parsed(gs, dom);
        let reg_names: Vec<String> = {
            let mut names = Vec::new();
            {
                let reg_guard = gs.registered_props.borrow();
                for (name, _, _, _) in reg_guard.iter() {
                    if !names.iter().any(|s: &String| s == name) {
                        names.push(name.clone());
                    }
                }
            }
            let eff = gs.effective_props_snap.borrow();
            let sheet = gs.sheet_parse_cache.borrow();
            if let Some(snap) = eff.as_ref().or_else(|| sheet.as_ref().map(|(_, p)| &p.3)) {
                for name in snap.names() {
                    if !names.iter().any(|s| s == name) {
                        names.push(name.to_string());
                    }
                }
            }
            names
        };
        if reg_names.is_empty() {
            return Vec::new();
        }
        return with_style_for_custom_direct(gs, dom, nid, None, |s, _, _| {
            if s.custom.is_empty() {
                return Vec::new();
            }
            let mut out = Vec::new();
            for name in &reg_names {
                if let Some(v) = s.custom.get(name.as_str()) {
                    out.push((name.clone(), v.clone()));
                }
            }
            out
        })
        .unwrap_or_default();
    }
    let (pseudo_kind, vp_override) = parse_custom_arg2(arg2);
    with_style_for_custom_direct(gs, dom, nid, vp_override, |s, vp, is_iframe| {
        let (custom_opt, fs) = match pseudo_kind {
            1 => s
                .pseudos
                .as_ref()
                .and_then(|p| p.before.as_ref())
                .map_or((None, None), |ps| (Some(&ps.custom), ps.font_size)),
            2 => s
                .pseudos
                .as_ref()
                .and_then(|p| p.after.as_ref())
                .map_or((None, None), |ps| (Some(&ps.custom), ps.font_size)),
            0 => (Some(&s.custom), s.font_size),
            _ => (None, None),
        };
        let mut out = Vec::with_capacity(custom_opt.map_or(0, |c| c.len()));
        if let Some(custom) = custom_opt {
            for (k, v) in custom.iter() {
                out.push((k.clone(), v.clone()));
            }
        }
        if !is_iframe {
            let fctx = custom_font_ctx(s, fs, vp);
            let eff_guard = gs.effective_props_snap.borrow();
            let sheet_guard = gs.sheet_parse_cache.borrow();
            let sheet_snap = eff_guard
                .as_ref()
                .or_else(|| sheet_guard.as_ref().map(|(_, p)| &p.3));
            let reg_guard = gs.registered_props.borrow();
            let _guard = diting_css::props::PropsScopeGuard::enter(sheet_snap, &reg_guard);
            let empty_custom;
            let custom_ref = match custom_opt {
                Some(c) => c,
                None => {
                    empty_custom = diting_css::CustomProps::new();
                    &empty_custom
                }
            };
            for (k, v) in diting_css::props::missing_initials_with_fonts(custom_ref, &fctx) {
                out.push((k, v));
            }
        }
        out
    })
    .unwrap_or_default()
}

#[cfg(feature = "screenshot")]
fn ensure_sheet_props_parsed(gs: &JsState, dom: &DomTree) {
    use std::hash::{Hash, Hasher};
    let env_sig = super::layout_run::sheet_cache::env_signature(gs);
    let env_hash = {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        env_sig.hash(&mut h);
        h.finish()
    };
    let (ext_len, ext_bytes) = {
        let ext = gs.ext_sheets.borrow();
        (ext.len(), ext.values().map(String::len).sum::<usize>())
    };
    let sheet_epoch = dom.stylesheet_epoch();
    let has_shadow = dom.has_shadow_roots();
    if let Some(prev) = gs.sheet_props_stamp.get()
        && prev.sheet_epoch == sheet_epoch
        && prev.ext_len == ext_len
        && prev.ext_bytes == ext_bytes
        && prev.has_shadow == has_shadow
        && prev.env_hash == env_hash
        && (!prev.expect_cache || gs.sheet_parse_cache.borrow().is_some())
    {
        return;
    }
    if has_shadow {
        super::layout_run::ensure_styles_needed(gs, dom, dom.layout_epoch(), None);
        let expect_cache = gs.sheet_parse_cache.borrow().is_some();
        gs.sheet_props_stamp
            .set(Some(super::state::SheetPropsStamp {
                sheet_epoch,
                ext_len,
                ext_bytes,
                has_shadow,
                env_hash,
                expect_cache,
            }));
        return;
    }
    enum SheetPropsAction {
        Empty,
        Keep,
        Store(u64, super::state::ParsedSheets),
    }
    let action = {
        let ext = gs.ext_sheets.borrow();
        let collected = super::layout_run::sheet_cache::collect_light_sheets(gs, dom, &ext);
        if collected.pieces.is_empty() {
            SheetPropsAction::Empty
        } else {
            let reg_props_snap = gs.registered_props.borrow().clone();
            let css_content_hash = super::layout_run::sheet_cache::hash_css_pieces(
                &collected.pieces,
                collected.css_bytes,
            );
            let light_css_key = super::layout_run::sheet_cache::light_css_cache_key(
                css_content_hash,
                collected.css_bytes,
                &reg_props_snap,
                &env_sig,
            );
            let hit = gs
                .sheet_parse_cache
                .borrow()
                .as_ref()
                .is_some_and(|(k, _)| *k == light_css_key);
            if hit {
                SheetPropsAction::Keep
            } else {
                let p = super::layout_run::sheet_cache::parse_css_pieces(
                    &collected.pieces,
                    collected.css_bytes,
                    gs.viewport,
                    gs.media_type,
                    &gs.media_overrides,
                    &env_sig,
                    &reg_props_snap,
                );
                SheetPropsAction::Store(light_css_key, p)
            }
        }
    };
    let expect_cache = match action {
        SheetPropsAction::Empty => {
            *gs.sheet_parse_cache.borrow_mut() = None;
            *gs.effective_props_snap.borrow_mut() = None;
            false
        }
        SheetPropsAction::Keep => {
            *gs.effective_props_snap.borrow_mut() = None;
            true
        }
        SheetPropsAction::Store(key, parsed) => {
            *gs.sheet_parse_cache.borrow_mut() = Some((key, parsed));
            *gs.effective_props_snap.borrow_mut() = None;
            true
        }
    };
    gs.sheet_props_stamp
        .set(Some(super::state::SheetPropsStamp {
            sheet_epoch,
            ext_len,
            ext_bytes,
            has_shadow,
            env_hash,
            expect_cache,
        }));
}

pub(super) fn registered_prop_info_impl(
    gs: &JsState,
    name: &str,
) -> Option<(String, bool, String)> {
    // `CSS.registerProperty` always takes precedence over `@property`, so an
    // exact hit in `registered_props` resolves in O(1) without touching TLS
    // registries or triggering a full cascade pass.
    {
        let reg_guard = gs.registered_props.borrow();
        if let Some((_, syn, inh, init)) = reg_guard.iter().rfind(|e| e.0 == name) {
            return diting_css::props::registered_info_for_js_entry(syn, *inh, init.as_deref())
                .map(|(s, i, iv)| (s, i, iv.unwrap_or_default()));
        }
    }
    #[cfg(feature = "screenshot")]
    {
        if let Some(dom) = gs.dom.as_ref() {
            ensure_sheet_props_parsed(gs, dom);
        }
        let eff = gs.effective_props_snap.borrow();
        let sheet = gs.sheet_parse_cache.borrow();
        let snap = eff.as_ref().or_else(|| sheet.as_ref().map(|(_, p)| &p.3));
        snap.and_then(|s| s.registered_info(name))
            .map(|(s, i, iv)| (s, i, iv.unwrap_or_default()))
    }
    #[cfg(not(feature = "screenshot"))]
    {
        let _ = name;
        None
    }
}

pub(super) fn registered_prop_entries_impl(gs: &JsState) -> Vec<(String, String, bool, String)> {
    #[cfg(feature = "screenshot")]
    let fctx = diting_css::FontCtx {
        own: 16.0,
        root: 16.0,
        viewport_w: gs.viewport.0,
        viewport_h: gs.viewport.1,
    };
    #[cfg(not(feature = "screenshot"))]
    let fctx = diting_css::FontCtx {
        own: 16.0,
        root: 16.0,
        viewport_w: 1920.0,
        viewport_h: 1000.0,
    };
    let mut out: Vec<(String, String, bool, String)> = Vec::new();
    {
        let reg_guard = gs.registered_props.borrow();
        for (name, syn, inh, init) in reg_guard.iter().rev() {
            if !out.iter().any(|e| e.0 == *name) {
                let resolved_init =
                    diting_css::props::initial_for_js_entry(syn, *inh, init.as_deref(), &fctx)
                        .unwrap_or_default();
                let syn_s = if syn.is_empty() {
                    "*".to_string()
                } else {
                    syn.clone()
                };
                out.push((name.clone(), syn_s, *inh, resolved_init));
            }
        }
    }
    #[cfg(feature = "screenshot")]
    {
        if let Some(dom) = gs.dom.as_ref() {
            ensure_sheet_props_parsed(gs, dom);
        }
        let eff = gs.effective_props_snap.borrow();
        let sheet = gs.sheet_parse_cache.borrow();
        if let Some(snap) = eff.as_ref().or_else(|| sheet.as_ref().map(|(_, p)| &p.3)) {
            for (name, syn, inh, init) in snap.resolved_entries(&fctx) {
                if !out.iter().any(|e| e.0 == name) {
                    let syn_s = if syn.is_empty() { "*".to_string() } else { syn };
                    out.push((name, syn_s, inh, init));
                }
            }
        }
    }
    out
}

/// Compact layout/scroll/viewport stamp for internal IO/RO recheck gating.
/// Empty when layout is burst-borrowed or screenshot layout state is absent
/// (callers treat empty as "always re-evaluate").
pub(super) fn observer_geom_stamp(st: &JsState) -> String {
    #[cfg(feature = "screenshot")]
    {
        st.geom_stamp_observed.set(true);
        if st.layout_burst_borrowed.get() {
            return String::new();
        }
        let (le, sg) = st
            .dom
            .as_ref()
            .map(|d| (d.layout_epoch(), d.scroll_gen()))
            .unwrap_or((0, 0));
        let lr = st.layout_rev.get();
        let (sx, sy) = st.scroll_offset;
        let (vw, vh) = st.viewport;
        format!(
            "{le}:{lr}:{sg}:{}:{}:{}:{}",
            sx.to_bits(),
            sy.to_bits(),
            vw.to_bits(),
            vh.to_bits()
        )
    }
    #[cfg(not(feature = "screenshot"))]
    {
        let _ = st;
        String::new()
    }
}

#[cfg(all(test, feature = "screenshot"))]
mod observer_geom_stamp_tests {
    use super::*;

    #[test]
    fn observer_geom_stamp_tracks_layout_paint_scroll_and_burst() {
        let dom = diting_dom::parse_html("<html><body><div id='a'></div></body></html>");
        let div = dom.query_selector("#a").unwrap().unwrap();
        let mut gs = JsState::new();
        gs.dom = Some(dom);

        let s0 = observer_geom_stamp(&gs);
        assert!(!s0.is_empty());

        let detached = gs
            .dom
            .as_ref()
            .unwrap()
            .new_node(diting_dom::NodeData::Text {
                contents: "x".into(),
            });
        assert_eq!(observer_geom_stamp(&gs), s0);

        gs.dom.as_ref().unwrap().append_child(div, detached);
        let s1 = observer_geom_stamp(&gs);
        assert_ne!(s1, s0);

        gs.drop_paint_only();
        let s2 = observer_geom_stamp(&gs);
        assert_ne!(s2, s1);

        gs.dom.as_ref().unwrap().set_node_scroll(div, 0.0, 42.0);
        let s3 = observer_geom_stamp(&gs);
        assert_ne!(s3, s2);

        gs.layout_burst_borrowed.set(true);
        assert!(observer_geom_stamp(&gs).is_empty());
    }
}
