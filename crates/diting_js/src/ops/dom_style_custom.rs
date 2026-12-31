//! Direct custom-property lookup, registered `@property` introspection, and
//! observer geometry stamp helpers split out of [`super::dom_style`].

#[cfg(feature = "screenshot")]
use std::collections::HashMap;
#[cfg(feature = "screenshot")]
use std::sync::Arc;

#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};

use super::JsState;
#[cfg(feature = "screenshot")]
use super::layout_run::{
    cached_iframe_layout_run, iframe_styles_only, parse_iframe_viewport_opts,
    with_iframe_styles_shared,
};

/// Zero-clone read view over `PersistentLayoutSession`'s `SharedStyleMap` plus
/// sparse per-node scrollbar/pseudo-overflow overrides.
#[cfg(feature = "screenshot")]
#[derive(Clone, Copy)]
pub(crate) struct SharedStylesRef<'a> {
    base: &'a diting_layout::SharedStyleMap,
    overrides: Option<&'a rustc_hash::FxHashMap<NodeId, Arc<diting_css::ComputedStyle>>>,
}

#[cfg(feature = "screenshot")]
impl<'a> SharedStylesRef<'a> {
    #[inline]
    pub(crate) fn new(
        base: &'a diting_layout::SharedStyleMap,
        overrides: Option<&'a rustc_hash::FxHashMap<NodeId, Arc<diting_css::ComputedStyle>>>,
    ) -> Self {
        Self { base, overrides }
    }

    #[inline]
    pub(crate) fn get_arc(&self, id: &NodeId) -> Option<&'a Arc<diting_css::ComputedStyle>> {
        self.overrides
            .and_then(|o| o.get(id))
            .or_else(|| self.base.get(id))
    }

    #[inline]
    pub(crate) fn get(&self, id: &NodeId) -> Option<&'a diting_css::ComputedStyle> {
        self.get_arc(id).map(Arc::as_ref)
    }

    #[inline]
    pub(crate) fn contains_key(&self, id: &NodeId) -> bool {
        self.base.contains_key(id) || self.overrides.is_some_and(|o| o.contains_key(id))
    }
}

/// Unified zero-clone lookup over owned `HashMap<NodeId, ComputedStyle>` and
/// `SharedStylesRef<'_>`.
#[cfg(feature = "screenshot")]
pub(crate) trait StyleMapView {
    fn get_style(&self, id: &NodeId) -> Option<&diting_css::ComputedStyle>;
    fn contains_style(&self, id: &NodeId) -> bool;
}

#[cfg(feature = "screenshot")]
impl StyleMapView for HashMap<NodeId, diting_css::ComputedStyle> {
    #[inline]
    fn get_style(&self, id: &NodeId) -> Option<&diting_css::ComputedStyle> {
        self.get(id)
    }
    #[inline]
    fn contains_style(&self, id: &NodeId) -> bool {
        self.contains_key(id)
    }
}

#[cfg(feature = "screenshot")]
impl StyleMapView for diting_layout::SharedStyleMap {
    #[inline]
    fn get_style(&self, id: &NodeId) -> Option<&diting_css::ComputedStyle> {
        self.get(id).map(Arc::as_ref)
    }
    #[inline]
    fn contains_style(&self, id: &NodeId) -> bool {
        self.contains_key(id)
    }
}

#[cfg(feature = "screenshot")]
impl StyleMapView for SharedStylesRef<'_> {
    #[inline]
    fn get_style(&self, id: &NodeId) -> Option<&diting_css::ComputedStyle> {
        self.get(id)
    }
    #[inline]
    fn contains_style(&self, id: &NodeId) -> bool {
        self.contains_key(id)
    }
}

/// Unified zero-clone lookup over packed `[f32; 4]` rects and `IncrementalLayoutOutput::rects`.
#[cfg(feature = "screenshot")]
pub(crate) trait RectMapView {
    fn get_rect(&self, id: &NodeId) -> Option<[f32; 4]>;
    fn contains_rect(&self, id: &NodeId) -> bool;
}

#[cfg(feature = "screenshot")]
impl RectMapView for HashMap<NodeId, [f32; 4]> {
    #[inline]
    fn get_rect(&self, id: &NodeId) -> Option<[f32; 4]> {
        self.get(id).copied()
    }
    #[inline]
    fn contains_rect(&self, id: &NodeId) -> bool {
        self.contains_key(id)
    }
}

#[cfg(feature = "screenshot")]
impl RectMapView for rustc_hash::FxHashMap<NodeId, diting_layout::Rect> {
    #[inline]
    fn get_rect(&self, id: &NodeId) -> Option<[f32; 4]> {
        self.get(id).map(|r| [r.x, r.y, r.width, r.height])
    }
    #[inline]
    fn contains_rect(&self, id: &NodeId) -> bool {
        self.contains_key(id)
    }
}

#[cfg(feature = "screenshot")]
impl<T: RectMapView + ?Sized> RectMapView for std::rc::Rc<T> {
    #[inline]
    fn get_rect(&self, id: &NodeId) -> Option<[f32; 4]> {
        (**self).get_rect(id)
    }
    #[inline]
    fn contains_rect(&self, id: &NodeId) -> bool {
        (**self).contains_rect(id)
    }
}

/// Unified zero-clone lookup over packed local geometry and `IncrementalLayoutOutput::local_geom`.
#[cfg(feature = "screenshot")]
pub(crate) trait LocalGeomView {
    fn get_local(&self, id: &NodeId) -> Option<([f32; 4], [f32; 6])>;
}

#[cfg(feature = "screenshot")]
impl LocalGeomView for HashMap<NodeId, ([f32; 4], [f32; 6])> {
    #[inline]
    fn get_local(&self, id: &NodeId) -> Option<([f32; 4], [f32; 6])> {
        self.get(id).copied()
    }
}

#[cfg(feature = "screenshot")]
impl LocalGeomView for rustc_hash::FxHashMap<NodeId, (diting_layout::Rect, [f32; 6])> {
    #[inline]
    fn get_local(&self, id: &NodeId) -> Option<([f32; 4], [f32; 6])> {
        self.get(id)
            .map(|(r, m)| ([r.x, r.y, r.width, r.height], *m))
    }
}

#[cfg(feature = "screenshot")]
impl<T: LocalGeomView + ?Sized> LocalGeomView for std::rc::Rc<T> {
    #[inline]
    fn get_local(&self, id: &NodeId) -> Option<([f32; 4], [f32; 6])> {
        (**self).get_local(id)
    }
}

#[cfg(feature = "screenshot")]
pub(crate) fn body_overflow_propagates_view<S: StyleMapView + ?Sized>(
    dom: &DomTree,
    styles: &S,
    body: NodeId,
    has_box: impl Fn(NodeId) -> bool,
) -> bool {
    let Some(html) = dom.get_node(body).and_then(|n| n.parent) else {
        return false;
    };
    let html_ov = styles
        .get_style(&html)
        .map(|s| s.effective_overflow())
        .unwrap_or(diting_css::Overflow::Visible);
    if html_ov != diting_css::Overflow::Visible {
        return false;
    }
    let first_body = dom.children(html).into_iter().find(|c| {
        dom.get_node(*c)
            .and_then(|n| {
                n.as_element()
                    .map(|e| e.local.to_ascii_lowercase().as_str() == "body")
            })
            .unwrap_or(false)
    });
    first_body == Some(body)
        && has_box(body)
        && styles
            .get_style(&body)
            .map(|s| s.effective_overflow())
            .unwrap_or(diting_css::Overflow::Visible)
            != diting_css::Overflow::Visible
}

#[cfg(feature = "screenshot")]
pub(crate) fn body_overflow_propagates_in_view<S: StyleMapView + ?Sized>(
    view: &diting_dom::DomReadView<'_>,
    styles: &S,
    body: NodeId,
    has_box: impl Fn(NodeId) -> bool,
) -> bool {
    let Some(html) = view.get(body).and_then(|n| n.parent) else {
        return false;
    };
    let html_ov = styles
        .get_style(&html)
        .map(|s| s.effective_overflow())
        .unwrap_or(diting_css::Overflow::Visible);
    if html_ov != diting_css::Overflow::Visible {
        return false;
    }
    let mut first_body = None;
    let mut c = view.get(html).and_then(|n| n.first_child);
    while let Some(cid) = c {
        let Some(cn) = view.get(cid) else { break };
        if cn
            .as_element()
            .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("body"))
        {
            first_body = Some(cid);
            break;
        }
        c = cn.next_sibling;
    }
    first_body == Some(body)
        && has_box(body)
        && styles
            .get_style(&body)
            .map(|s| s.effective_overflow())
            .unwrap_or(diting_css::Overflow::Visible)
            != diting_css::Overflow::Visible
}

#[cfg(feature = "screenshot")]
pub(crate) fn is_viewport_fixed_in_view<S: StyleMapView + ?Sized>(
    view: &diting_dom::DomReadView<'_>,
    styles: &S,
    node: NodeId,
    root: NodeId,
) -> bool {
    if !styles
        .get_style(&node)
        .is_some_and(|st| st.position == Some(diting_css::PositionMode::Fixed))
    {
        return false;
    }
    let mut cur = view.flat_parent(node);
    while let Some(id) = cur {
        if id == root {
            return true;
        }
        if styles
            .get_style(&id)
            .is_some_and(|st| st.creates_fixed_containing_block())
        {
            return false;
        }
        cur = view.flat_parent(id);
    }
    true
}

#[cfg(feature = "screenshot")]
pub(crate) fn is_viewport_fixed_view<S: StyleMapView + ?Sized>(
    dom: &DomTree,
    styles: &S,
    node: NodeId,
    root: NodeId,
) -> bool {
    if !styles
        .get_style(&node)
        .is_some_and(|st| st.position == Some(diting_css::PositionMode::Fixed))
    {
        return false;
    }
    let mut cur = super::hit_test::flat_parent(dom, node);
    while let Some(id) = cur {
        if id == root {
            return true;
        }
        if styles
            .get_style(&id)
            .is_some_and(|st| st.creates_fixed_containing_block())
        {
            return false;
        }
        cur = super::hit_test::flat_parent(dom, id);
    }
    true
}

#[cfg(feature = "screenshot")]
pub(crate) fn is_in_viewport_fixed_subtree_view<S: StyleMapView + ?Sized>(
    dom: &DomTree,
    styles: &S,
    node: NodeId,
    root: NodeId,
) -> bool {
    let mut cur = Some(node);
    while let Some(id) = cur {
        if id == root {
            break;
        }
        if is_viewport_fixed_view(dom, styles, id, root) {
            return true;
        }
        cur = super::hit_test::flat_parent(dom, id);
    }
    false
}

#[cfg(feature = "screenshot")]
pub(crate) fn is_element_scroller_view<R: RectMapView + ?Sized, S: StyleMapView + ?Sized>(
    dom: &DomTree,
    rects: &R,
    styles: &S,
    id: NodeId,
) -> bool {
    if !rects.contains_rect(&id) {
        return false;
    }
    let Some(s) = styles.get_style(&id) else {
        return false;
    };
    let tag = dom
        .with_node(id, |n| {
            n.as_element()
                .map(|e| e.local.to_ascii_lowercase().to_string())
        })
        .flatten();
    if tag.as_deref() == Some("input") {
        return true;
    }
    if !(s.clips_descendants() && s.effective_overflow() != diting_css::Overflow::Clip) {
        return false;
    }
    match tag.as_deref() {
        Some("html") => false,
        Some("body") => {
            !body_overflow_propagates_view(dom, styles, id, |x| rects.contains_rect(&x))
        }
        _ => true,
    }
}

/// Zero-allocation single-node `display: none` ancestor walk.
#[cfg(feature = "screenshot")]
pub(crate) fn has_display_none_direct<S: StyleMapView + ?Sized>(
    dom: &DomTree,
    styles: &S,
    doc_root: NodeId,
    nid: NodeId,
) -> Option<bool> {
    let mut cur = Some(nid);
    for _ in 0..4096 {
        let Some(id) = cur else {
            return Some(false);
        };
        if let Some(p) = dom.with_node(id, |n| n.parent).flatten()
            && dom.shadow_root(p).is_some()
            && dom.assigned_slot(id).is_none()
        {
            return None;
        }
        let st = styles.get_style(&id)?;
        if st.display == Some(diting_css::Display::None) {
            return Some(true);
        }
        cur = super::layout_run::incremental::flat_elem_parent_within(dom, id, doc_root);
    }
    Some(false)
}

/// Materialize only `nid`'s flat-tree ancestor chain (plus `html`/`body`) into
/// tiny local maps so `cssom_value` / `cssom_used` resolve without cloning any
/// `ComputedStyle` payloads (`Arc::clone` only).
#[cfg(feature = "screenshot")]
#[allow(clippy::type_complexity)]
pub(crate) fn collect_ancestor_cssom_slice(
    dom: &DomTree,
    doc_root: NodeId,
    nid: NodeId,
    rects_opt: Option<&rustc_hash::FxHashMap<NodeId, diting_layout::Rect>>,
    styles: SharedStylesRef<'_>,
    local_opt: Option<&rustc_hash::FxHashMap<NodeId, (diting_layout::Rect, [f32; 6])>>,
) -> (
    HashMap<NodeId, [f32; 4]>,
    diting_layout::SharedStyleMap,
    HashMap<NodeId, ([f32; 4], [f32; 6])>,
) {
    let doc_root = if dom.shadow_host(doc_root).is_some() {
        super::layout_run::incremental::subtree_doc_root(dom, doc_root)
    } else {
        doc_root
    };
    let mut r_map = HashMap::with_capacity(16);
    let mut s_map = rustc_hash::FxHashMap::with_capacity_and_hasher(16, Default::default());
    let mut l_map = HashMap::with_capacity(16);
    let mut push = |id: NodeId| {
        if s_map.contains_key(&id) {
            return;
        }
        if let Some(st) = styles.get_arc(&id) {
            s_map.insert(id, Arc::clone(st));
        }
        if let Some(rm) = rects_opt
            && let Some(r) = rm.get(&id)
        {
            r_map.insert(id, [r.x, r.y, r.width, r.height]);
        }
        if let Some(lm) = local_opt
            && let Some((r, m)) = lm.get(&id)
        {
            l_map.insert(id, ([r.x, r.y, r.width, r.height], *m));
        }
    };
    let mut cur = Some(nid);
    for _ in 0..512 {
        let Some(id) = cur else { break };
        push(id);
        cur = super::layout_run::incremental::flat_elem_parent_within(dom, id, doc_root);
    }
    if let Some(hr) = super::dom_style::root_html_node(dom, doc_root, &styles) {
        push(hr);
        if let Some(b) = super::layout_run::incremental::doc_body_node(dom, Some(hr)) {
            push(b);
        }
    }
    (r_map, s_map, l_map)
}

#[cfg(feature = "screenshot")]
fn parse_len_pct(tok: &str, basis: f64) -> Option<f64> {
    let t = tok.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(p) = t.strip_suffix('%') {
        let n = p.trim().parse::<f64>().ok()?;
        return n.is_finite().then_some(basis * n / 100.0);
    }
    if let Some(px) = t.strip_suffix("px") {
        let n = px.trim().parse::<f64>().ok()?;
        return n.is_finite().then_some(n);
    }
    if let Some(rem) = t.strip_suffix("rem").or_else(|| t.strip_suffix("em")) {
        let n = rem.trim().parse::<f64>().ok()?;
        return n.is_finite().then_some(n * 16.0);
    }
    if let Some(pt) = t.strip_suffix("pt") {
        let n = pt.trim().parse::<f64>().ok()?;
        return n.is_finite().then_some(n * (96.0 / 72.0));
    }
    let n = t.parse::<f64>().ok()?;
    (n == 0.0).then_some(0.0)
}

#[cfg(feature = "screenshot")]
fn extract_fn_args<'a>(raw: &'a str, name: &str) -> Option<&'a str> {
    let lower = raw.to_ascii_lowercase();
    let needle = format!("{name}(");
    let pos = lower.find(&needle)?;
    let after = &raw[pos + needle.len()..];
    let mut depth = 1i32;
    for (i, ch) in after.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(after[..i].trim());
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(feature = "screenshot")]
pub(crate) fn parse_clip_path_inset(
    clip_path: &str,
    bx: f64,
    by: f64,
    bw: f64,
    bh: f64,
) -> Option<(f64, f64, f64, f64)> {
    let trimmed = clip_path.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    let args = extract_fn_args(trimmed, "inset")?;
    let before_round: Vec<&str> = args
        .split_whitespace()
        .take_while(|t| !t.eq_ignore_ascii_case("round"))
        .collect();
    let (t, r, b, l) = match before_round.as_slice() {
        [a] => (
            parse_len_pct(a, bh)?,
            parse_len_pct(a, bw)?,
            parse_len_pct(a, bh)?,
            parse_len_pct(a, bw)?,
        ),
        [tb, lr] => (
            parse_len_pct(tb, bh)?,
            parse_len_pct(lr, bw)?,
            parse_len_pct(tb, bh)?,
            parse_len_pct(lr, bw)?,
        ),
        [t, lr, b] => (
            parse_len_pct(t, bh)?,
            parse_len_pct(lr, bw)?,
            parse_len_pct(b, bh)?,
            parse_len_pct(lr, bw)?,
        ),
        [t, r, b, l] => (
            parse_len_pct(t, bh)?,
            parse_len_pct(r, bw)?,
            parse_len_pct(b, bh)?,
            parse_len_pct(l, bw)?,
        ),
        _ => return None,
    };
    Some((bx + l, by + t, bx + bw - r, by + bh - b))
}

#[cfg(feature = "screenshot")]
pub(crate) fn style_has_bailout_transform(st: &diting_css::ComputedStyle) -> bool {
    if st.transform_3d.is_some() {
        return true;
    }
    if let Some(t) = st.effective_transform() {
        let det = f64::from(t.a) * f64::from(t.d) - f64::from(t.b) * f64::from(t.c);
        if !det.is_finite() || det.abs() <= 1e-4 {
            return true;
        }
    }
    false
}

#[cfg(feature = "screenshot")]
pub(crate) fn style_padding_sides_px(st: &diting_css::ComputedStyle) -> [f64; 4] {
    let side = |l: Option<diting_css::Length>| match l {
        Some(diting_css::Length::Px(v)) if v.is_finite() => f64::from(v.max(0.0)),
        _ => 0.0,
    };
    [
        side(st.padding.top),
        side(st.padding.right),
        side(st.padding.bottom),
        side(st.padding.left),
    ]
}

#[cfg(feature = "screenshot")]
#[inline]
pub(crate) fn clean_f32_coord(v: f64) -> f64 {
    if !v.is_finite() || v == 0.0 {
        return 0.0;
    }
    if v.abs() < 262_144.0 && (v * 64.0).fract() == 0.0 {
        return v;
    }
    use std::io::Write;
    let mut buf = [0u8; 32];
    let mut cur = std::io::Cursor::new(&mut buf[..]);
    if write!(cur, "{}", v as f32).is_ok() {
        let n = cur.position() as usize;
        if let Ok(s) = std::str::from_utf8(&buf[..n])
            && let Ok(parsed) = s.parse::<f64>()
        {
            return parsed;
        }
    }
    v
}

#[cfg(feature = "screenshot")]
pub(crate) fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    let hb = haystack.as_bytes();
    let nb = needle_lower.as_bytes();
    if nb.is_empty() || hb.len() < nb.len() {
        return false;
    }
    hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

#[cfg(feature = "screenshot")]
pub(crate) fn establishes_fixed_cb(
    st: &diting_css::ComputedStyle,
    include_preserve_3d: bool,
) -> bool {
    if st.creates_fixed_containing_block() || st.transform_3d.is_some() {
        return true;
    }
    if include_preserve_3d && st.transform_style_preserve_3d {
        return true;
    }
    if let Some(ref rl) = st.rare_layout {
        if let Some(ref c) = rl.contain_raw
            && c.split_ascii_whitespace().any(|t| {
                t.eq_ignore_ascii_case("paint")
                    || t.eq_ignore_ascii_case("layout")
                    || t.eq_ignore_ascii_case("strict")
                    || t.eq_ignore_ascii_case("content")
            })
        {
            return true;
        }
        if let Some(ref wc) = rl.will_change
            && wc
                .split(|ch: char| ch == ',' || ch.is_ascii_whitespace())
                .any(|t| {
                    t.eq_ignore_ascii_case("transform")
                        || t.eq_ignore_ascii_case("perspective")
                        || t.eq_ignore_ascii_case("filter")
                        || t.eq_ignore_ascii_case("backdrop-filter")
                        || (include_preserve_3d
                            && (t.eq_ignore_ascii_case("contain")
                                || t.eq_ignore_ascii_case("transform-style")))
                })
        {
            return true;
        }
    }
    false
}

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
    let tree_root = super::layout_run::incremental::subtree_doc_root(dom, nid);
    let is_iframe = vp_override.is_some() && !dom.is_connected(nid) && tree_root != dom.document();
    if is_iframe {
        let (vw, vh, no_scroll) = vp_override
            .map(parse_iframe_viewport_opts)
            .unwrap_or((300.0, 150.0, false));
        if let Some(res) =
            with_iframe_styles_shared(gs, dom, tree_root, vw, vh, no_scroll, |styles| {
                styles.get(&nid).map(|s| f(s, (vw, vh), true))
            })
        {
            return res;
        }
        if let Some(run) = cached_iframe_layout_run(gs, dom, tree_root, vw, vh, no_scroll) {
            let style = run.2.get(&nid)?;
            return Some(f(style, (vw, vh), true));
        }
        let styles = iframe_styles_only(gs, dom, tree_root, vw, vh);
        let style = styles.get(&nid)?;
        return Some(f(style, (vw, vh), true));
    }
    let epoch = super::layout_run::ensure_styles_needed(gs, dom, dom.layout_epoch(), Some(nid));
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

    #[test]
    fn shadow_dom_iframe_custom_prop_resolves_canonical_root() {
        use diting_dom::{NodeData, ShadowRootMode, parse_html};
        use diting_html5ever::{LocalName, QualName, ns};

        let dom = parse_html("<html><body></body></html>");
        let gs = JsState::new();
        let mk_el = |tag: &str, style: &str| {
            let id = dom.new_node(NodeData::Element {
                name: QualName::new(None, ns!(html), LocalName::from(tag)),
                attrs: Vec::new(),
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            });
            if !style.is_empty() {
                dom.set_attribute_noted(id, "style", style);
            }
            id
        };

        let iframe_root = mk_el("html", "--accent: rgb(12, 34, 56)");
        let iframe_body = mk_el("body", "margin:0");
        let host = mk_el("div", "");
        dom.append_child(iframe_root, iframe_body);
        dom.append_child(iframe_body, host);

        let sr = dom
            .attach_shadow_root(host, ShadowRootMode::Open)
            .expect("attach shadow root");
        let inner = mk_el("div", "");
        dom.append_child(sr, inner);

        let val = dom_custom_prop_for_impl(&gs, &dom, inner, "|vp=400,300", "--accent");
        assert_eq!(val, "rgb(12, 34, 56)");

        let slot_roots: Vec<NodeId> = gs
            .incremental_sessions
            .borrow()
            .iframes
            .iter()
            .map(|(root, _)| *root)
            .collect();
        assert_eq!(
            slot_roots,
            vec![iframe_root],
            "custom prop query in iframe ShadowRoot must reuse canonical iframe_root slot"
        );
    }
}
