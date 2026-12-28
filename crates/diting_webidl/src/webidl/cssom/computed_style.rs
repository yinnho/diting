//! Native `Window.getComputedStyle` with per-realm Rust FIFO snapshot
//! cache (`WebidlRealmState::cs_cache`) and `v8::Proxy`-backed `CSSStyleDeclaration` surface.
//!
//! Replaces `computed_style.js`.

mod snapshot;

use std::collections::HashSet;
use v8::Local;

use self::snapshot::{
    FastPropOutcome, call_custom_op, perspective_origin_local_wh, refresh_rendered,
    try_fast_prop_lookup,
};
pub(crate) use self::snapshot::{current_snapshot_epoch, refresh_rendered_for_ctx};
use super::computed_style_norm::{
    cb_cs_px_set, cb_cs_readonly_throw, columns_string, css_animation_shorthand, css_collapse4,
    css_computed_color, css_computed_keyword, css_expand4, css_pair, css_transition_shorthand,
    emphasis_style, font_synthesis_bits, is_computed_color_prop, is_css_wide_kw, is_len_unit_tok,
    is_rebuilt_shorthand, parse_border_edge, parse_columns, parse_text_decoration, prop_to_kebab,
};
pub(crate) use super::computed_style_norm::{is_empty_computed_style, normalize_pseudo_elt};
pub use super::computed_style_proxy::install_computed_style;
use super::computed_style_proxy::{
    cb_cs_get_prop_val, cb_cs_item_checked, cb_cs_px_get, cb_cs_px_get_proto, cb_cs_px_gopd,
    cb_cs_px_has, cb_cs_px_own_keys, cb_get_computed_style,
};
use super::computed_style_tables::default_kebab;
use crate::webidl::core::v8_util::{
    as_arr, as_map, as_obj, idx_obj, idx_str, priv_get, priv_set, prop_bool, prop_fn, prop_obj,
    set_prop_str, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_method, get_prop, v8_str};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_get_computed_style, cb_cs_lookup_fn, cb_cs_get_prop_val, cb_cs_item_checked,
    cb_cs_px_get, cb_cs_px_set, cb_cs_px_own_keys, cb_cs_px_gopd, cb_cs_px_has,
    cb_cs_px_get_proto, cb_cs_readonly_throw,
);

#[rustfmt::skip]
const CURRENTCOLOR_PROPS: &[&str] = &[
    "-webkit-text-fill-color", "-webkit-text-stroke-color", "-webkit-text-emphasis-color",
    "outline-color", "text-decoration-color", "text-emphasis-color", "column-rule-color",
    "border-block-start-color", "border-block-end-color", "border-inline-start-color",
    "border-inline-end-color", "row-rule-color", "caret-color",
];

const EMPHASIS_KW: &[&str] = &[
    "none",
    "dot",
    "circle",
    "double-circle",
    "triangle",
    "sesame",
    "filled",
    "open",
];

/// Hard cap on per-realm cached `getComputedStyle` snapshots retained in
/// `WebidlRealmState::cs_cache` (FIFO eviction ring prevents V8 wrapper retention
/// from accumulating hundreds/thousands of snapshots on long-lived pages).
const CS_CACHE_CAP: usize = 64;

struct CsRing {
    entries: Vec<(u32, v8::Global<v8::Object>, bool)>,
    head: usize,
}

impl CsRing {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            head: 0,
        }
    }

    fn get(&self, nid: u32) -> Option<&v8::Global<v8::Object>> {
        self.entries
            .iter()
            .find(|(k, _, _)| *k == nid)
            .map(|(_, g, _)| g)
    }

    fn is_definitely_empty(&self, nid: u32) -> bool {
        self.entries
            .iter()
            .find(|(k, _, _)| *k == nid)
            .is_some_and(|(_, _, populated)| !*populated)
    }

    fn mark_populated(&mut self, nid: u32) {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _, _)| *k == nid) {
            slot.2 = true;
        }
    }

    fn insert(&mut self, nid: u32, snap: v8::Global<v8::Object>) {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _, _)| *k == nid) {
            slot.1 = snap;
            slot.2 = false;
            return;
        }
        if self.entries.len() < CS_CACHE_CAP {
            self.entries.push((nid, snap, false));
        } else {
            self.entries[self.head] = (nid, snap, false);
            self.head = (self.head + 1) % CS_CACHE_CAP;
        }
    }

    fn has(&self, nid: u32) -> bool {
        self.entries.iter().any(|(k, _, _)| *k == nid)
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.head = 0;
    }

    fn evict_nids(&mut self, nids: &HashSet<u32>) {
        if self.entries.is_empty() || nids.is_empty() {
            return;
        }
        self.entries.retain(|(k, _, _)| !nids.contains(k));
        if self.entries.is_empty() {
            self.head = 0;
        } else if self.head >= self.entries.len() {
            self.head %= self.entries.len();
        }
    }
}

/// Per-realm bounded FIFO cache for `getComputedStyle` snapshots (owned by
/// `WebidlRealmState` and cleared on realm teardown before V8 Context disposal).
pub(crate) struct ComputedStyleCache {
    elem: CsRing,
    pseudo: CsRing,
}

impl ComputedStyleCache {
    pub(crate) fn new() -> Self {
        Self {
            elem: CsRing::new(),
            pseudo: CsRing::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.elem.clear();
        self.pseudo.clear();
    }

    pub(crate) fn has_elem_nid(&self, nid: u32) -> bool {
        self.elem.has(nid)
    }

    pub(crate) fn is_elem_definitely_empty(&self, nid: u32) -> bool {
        self.elem.is_definitely_empty(nid)
    }

    pub(crate) fn mark_elem_populated(&mut self, nid: u32) {
        self.elem.mark_populated(nid);
    }

    pub(crate) fn evict_nids(&mut self, nids: &HashSet<u32>) {
        self.elem.evict_nids(nids);
        self.pseudo.evict_nids(nids);
    }
}

pub(crate) fn cs_elem_snapshot_definitely_empty(scope: &v8::PinScope<'_, '_>, nid: u32) -> bool {
    crate::realm_state::with_active_realm_ref(scope, |st| {
        st.cs_cache.borrow().is_elem_definitely_empty(nid)
    })
    .unwrap_or(false)
}

pub(crate) fn mark_cs_elem_snapshot_populated(scope: &v8::PinScope<'_, '_>, nid: u32) {
    let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
        st.cs_cache.borrow_mut().mark_elem_populated(nid);
    });
}

/// Evict cached `getComputedStyle` snapshots for unloaded iframe `NodeId`s.
pub(crate) fn cs_cache_evict_nids(scope: &v8::PinScope<'_, '_>, nids: &HashSet<u32>) {
    if nids.is_empty() {
        return;
    }
    if crate::realm_state::with_active_realm_ref(scope, |st| {
        st.cs_cache.borrow_mut().evict_nids(nids);
    })
    .is_none()
        && let Some(st) = crate::realm_state::realm_from_scope(scope)
    {
        st.cs_cache.borrow_mut().evict_nids(nids);
    }
}

/// Inspect whether the active realm's `getComputedStyle` snapshot cache retains
/// an entry for element `nid` (used by eviction-cap tests).
pub fn cs_cache_has_elem_nid(scope: &v8::PinScope<'_, '_>, nid: u32) -> bool {
    crate::realm_state::realm_from_scope(scope)
        .is_some_and(|st| st.cs_cache.borrow().has_elem_nid(nid))
}

pub(crate) fn get_snapshot_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
) -> Local<'s, v8::Object> {
    let Some(el_obj) = as_obj(el).filter(|_| !el.is_null()) else {
        return new_empty_snapshot(scope);
    };
    if let Some(nid) =
        crate::dom_wrapper::dom_node_nid(scope, el_obj).and_then(|n| u32::try_from(n).ok())
        && let Some(realm) = crate::realm_state::realm_from_scope(scope)
    {
        if let Some(pn) = pseudo_name {
            let per_pseudo_opt = realm
                .cs_cache
                .borrow()
                .pseudo
                .get(nid)
                .map(|g| v8::Local::new(scope, g))
                .and_then(as_map);
            let per_pseudo = match per_pseudo_opt {
                Some(m) => m,
                None => {
                    let m = v8::Map::new(scope);
                    let m_obj: Local<v8::Object> = m.into();
                    realm
                        .cs_cache
                        .borrow_mut()
                        .pseudo
                        .insert(nid, v8::Global::new(scope, m_obj));
                    m
                }
            };
            let pk = v8_str(scope, pn);
            if let Some(hit) = per_pseudo
                .get(scope, pk.into())
                .filter(|v| !v.is_undefined())
                .and_then(as_obj)
            {
                return hit;
            }
            let snap = new_empty_snapshot(scope);
            let _ = per_pseudo.set(scope, pk.into(), snap.into());
            return snap;
        }
        if let Some(hit) = realm
            .cs_cache
            .borrow()
            .elem
            .get(nid)
            .map(|g| v8::Local::new(scope, g))
        {
            return hit;
        }
        let snap = new_empty_snapshot(scope);
        realm
            .cs_cache
            .borrow_mut()
            .elem
            .insert(nid, v8::Global::new(scope, snap));
        return snap;
    }
    // Non-DOM fallback objects (no `nid` or unattached bare Vm): private slot on `el_obj`.
    if let Some(pn) = pseudo_name {
        let per_pseudo = match priv_get(scope, el_obj, b"diting#cs_psnap").and_then(as_map) {
            Some(m) => m,
            None => {
                let m = v8::Map::new(scope);
                priv_set(scope, el_obj, b"diting#cs_psnap", m.into());
                m
            }
        };
        let pk = v8_str(scope, pn);
        if let Some(hit) = per_pseudo
            .get(scope, pk.into())
            .filter(|v| !v.is_undefined())
            .and_then(as_obj)
        {
            return hit;
        }
        let snap = new_empty_snapshot(scope);
        let _ = per_pseudo.set(scope, pk.into(), snap.into());
        return snap;
    }
    if let Some(hit) = priv_get(scope, el_obj, b"diting#cs_snap").and_then(as_obj) {
        return hit;
    }
    let snap = new_empty_snapshot(scope);
    priv_set(scope, el_obj, b"diting#cs_snap", snap.into());
    snap
}

/// Fresh unpopulated snapshot object. All snapshot readers treat missing
/// properties as defaults (`epoch = -1`, `rendered = null`, `customAll = false`,
/// `customKeys = null`, `hasLayout = false`), saving 5 V8 property writes per
/// `getComputedStyle(el)` call when the direct single-property fast path hits.
fn new_empty_snapshot<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Object> {
    v8::Object::new(scope)
}

fn dimension_for(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Value>,
    name: &str,
) -> Option<String> {
    let fld = match name {
        "width" | "inline-size" | "client-width" | "offset-width" => "width",
        "height" | "block-size" | "client-height" | "offset-height" => "height",
        "left" => "left",
        "top" => "top",
        "right" => "right",
        "bottom" => "bottom",
        _ => return None,
    };
    let el_o = as_obj(el).filter(|_| !el.is_null_or_undefined())?;
    v8::tc_scope!(let tc, scope);
    let res = call_method(tc, el_o, "getBoundingClientRect", &[]);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    let r_obj = res.filter(|v| !v.is_null_or_undefined()).and_then(as_obj)?;
    let fv = get_prop(tc, r_obj, fld).filter(|v| !v.is_null_or_undefined())?;
    let s = fv.to_string(tc)?.to_rust_string_lossy(tc);
    Some(format!("{s}px"))
}

fn read_inline_prop(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    prop: &str,
) -> String {
    if get_prop(scope, target, "getPropertyValue").is_none_or(|v| !v.is_function()) {
        return String::new();
    }
    let pv = v8_str(scope, prop);
    v8::tc_scope!(let tc, scope);
    let out = call_method(tc, target, "getPropertyValue", &[pv.into()])
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc))
        .unwrap_or_default();
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
    // Never leak raw unresolved `var(...)` tokens through the inline fallback.
    if out
        .as_bytes()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"var("))
    {
        return String::new();
    }
    out
}

pub(crate) fn rendered_own_prop(
    scope: &mut v8::PinScope<'_, '_>,
    snapshot: Local<'_, v8::Object>,
    key: &str,
) -> Option<String> {
    if key.starts_with('_') {
        return None;
    }
    rendered_raw_prop(scope, snapshot, key)
}

fn rendered_raw_prop(
    scope: &mut v8::PinScope<'_, '_>,
    snapshot: Local<'_, v8::Object>,
    key: &str,
) -> Option<String> {
    let rend = get_prop(scope, snapshot, "rendered")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj)?;
    let ks = v8_str(scope, key);
    if !rend.has_own_property(scope, ks.into()).unwrap_or(false) {
        return None;
    }
    rend.get(scope, ks.into())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
}

pub(crate) fn cs_lookup_impl(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let arg0 = args.get(0);
    if !arg0.is_string() {
        rv.set(v8_str(scope, "").into());
        return None;
    }
    let prop = arg0.to_rust_string_lossy(scope);
    let global = scope.get_current_context().global(scope);
    let val = lookup_prop(scope, global, ctx, &prop);
    rv.set(v8_str(scope, &val).into());
    Some(())
}

webidl_cb!(pub(crate) fn cb_cs_lookup_fn(scope, args, mut rv) -> Option<()> {
    cs_lookup_impl(scope, &args, &mut rv)?;
});

// `ctx` Array layout: [0: el, 1: target(style), 2: pseudoName_or_null, 3: snapshot, 4: lookup_fn]
pub(crate) fn lookup_prop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    raw_prop: &str,
) -> String {
    if is_empty_computed_style(scope, ctx) {
        return String::new();
    }
    let el = ctx
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let pseudo_opt = idx_str(scope, ctx, 2);
    let kebab = prop_to_kebab(raw_prop);
    let already_sampled = if pseudo_opt.is_none() {
        crate::webidl::anim::anim_custom_sync::sync_live_custom_anim_overrides(
            scope,
            global,
            as_obj(el),
            &kebab,
        )
    } else {
        false
    };
    let base = lookup_prop_base(scope, global, ctx, raw_prop);
    if already_sampled {
        if let Some(el_obj) = as_obj(el) {
            crate::webidl::anim::anim_interp::seed_before_prop(
                scope, global, el_obj, &kebab, &base,
            );
        }
        return base;
    }
    if let Some(snapshot) = idx_obj(scope, ctx, 3)
        && let Some(anim_v) = crate::webidl::anim::anim_interp::flush_and_sample(
            scope,
            global,
            el,
            pseudo_opt.as_deref(),
            &kebab,
            &base,
            snapshot,
        )
    {
        return anim_v;
    }
    base
}

fn inline_non_wide(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    pseudo_ref: Option<&str>,
    prop: &str,
) -> Option<String> {
    if pseudo_ref.is_some() {
        return None;
    }
    let spec = read_inline_prop(scope, target, prop);
    (!spec.is_empty() && !is_css_wide_kw(&spec)).then_some(spec)
}

fn fill_prop(
    dst: &mut String,
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    prop: &str,
) {
    if dst.is_empty() {
        *dst = lookup_prop(scope, global, ctx, prop);
    }
}

fn lookup_sides4(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    prefix: &str,
) -> String {
    let p = |s: &str| {
        if prefix.is_empty() {
            s.to_string()
        } else {
            format!("{prefix}-{s}")
        }
    };
    let t = lookup_prop(scope, global, ctx, &p("top"));
    let r = lookup_prop(scope, global, ctx, &p("right"));
    let b = lookup_prop(scope, global, ctx, &p("bottom"));
    let l = lookup_prop(scope, global, ctx, &p("left"));
    css_collapse4(&t, &r, &b, &l)
}

fn lookup_edge_tri(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    prefix: &str,
) -> Option<String> {
    let w = lookup_prop(scope, global, ctx, &format!("{prefix}-width"));
    let s = lookup_prop(scope, global, ctx, &format!("{prefix}-style"));
    let c = lookup_prop(scope, global, ctx, &format!("{prefix}-color"));
    (!w.is_empty() && !s.is_empty() && !c.is_empty()).then(|| format!("{w} {s} {c}"))
}

fn lookup_all<const N: usize>(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    names: [&str; N],
) -> Option<[String; N]> {
    let vals = names.map(|n| lookup_prop(scope, global, ctx, n));
    vals.iter().all(|v| !v.is_empty()).then_some(vals)
}

fn lookup_prop_base(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    raw_prop: &str,
) -> String {
    let el = ctx
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let pseudo_opt = idx_str(scope, ctx, 2);
    let pseudo_ref = pseudo_opt.as_deref();
    let Some(snapshot) = idx_obj(scope, ctx, 3) else {
        return String::new();
    };

    let kebab = prop_to_kebab(raw_prop);
    if pseudo_ref.is_none()
        && matches!(
            kebab.as_str(),
            "background-image" | "mask-image" | "list-style-image" | "border-image-source"
        )
        && let Some(resolved) = super::css_dom::inline_url_prop_resolved(scope, el, &kebab)
    {
        return resolved;
    }
    let need_layout = super::computed_style_proxy::prop_needs_layout(&kebab);
    match try_fast_prop_lookup(scope, global, el, pseudo_ref, snapshot, &kebab, need_layout) {
        FastPropOutcome::Hit(hit) => {
            if kebab == "font-family" {
                return super::css_dom::canon_font_family(&hit).unwrap_or(hit);
            }
            return hit;
        }
        FastPropOutcome::SnapshotFreshMiss => {}
        FastPropOutcome::NeedsRefresh => {
            refresh_rendered(scope, global, el, pseudo_ref, snapshot, need_layout);
            if let Some(hit) = rendered_own_prop(scope, snapshot, &kebab) {
                if kebab == "font-family" {
                    return super::css_dom::canon_font_family(&hit).unwrap_or(hit);
                }
                return hit;
            }
        }
    }
    let target = super::computed_style_proxy::ensure_cs_style_target(scope, global, ctx);
    let has_rendered =
        get_prop(scope, snapshot, "rendered").is_some_and(|v| v.is_object() && !v.is_null());
    // When `snapshot.rendered` is populated for a connected node, resolve `--*`
    // lazily via `op_dom_custom_prop` (caching non-empty hits on `rendered`)
    // and NEVER fall back to raw inline (guaranteed-invalid).
    if kebab.starts_with("--") && has_rendered {
        if prop_bool(scope, snapshot, "customAll") {
            return String::new();
        }
        let val = call_custom_op(
            scope,
            global,
            el,
            pseudo_ref,
            "op_dom_custom_prop",
            Some(&kebab),
        )
        .unwrap_or_default();
        if !val.is_empty()
            && let Some(rend) = prop_obj(scope, snapshot, "rendered")
        {
            set_prop_str(scope, rend, &kebab, &val);
        }
        return val;
    }

    if pseudo_ref.is_none()
        && matches!(kebab.as_str(), "left" | "top" | "right" | "bottom")
        && let Some(dim) = dimension_for(scope, el, &kebab)
    {
        return dim;
    }

    if pseudo_ref.is_none()
        && let Some(used_fn) = prop_fn(scope, global, "__usedSize")
    {
        let used_kebab = match kebab.as_str() {
            "inline-size" | "block-size" => {
                let wm = lookup_prop(scope, global, ctx, "writing-mode");
                let vertical = matches!(
                    wm.as_str(),
                    "vertical-rl" | "vertical-lr" | "sideways-rl" | "sideways-lr"
                );
                if (kebab == "inline-size") != vertical {
                    "width"
                } else {
                    "height"
                }
            }
            other => other,
        };
        let kv = v8_str(scope, used_kebab);
        let lfn = ctx
            .get_index(scope, 4)
            .filter(|v| v.is_function())
            .unwrap_or_else(|| {
                if let Some(f) = v8::Function::builder_raw(cb_cs_lookup_fn)
                    .data(ctx.into())
                    .constructor_behavior(v8::ConstructorBehavior::Throw)
                    .build(scope)
                {
                    ctx.set_index(scope, 4, f.into());
                    f.into()
                } else {
                    v8::undefined(scope).into()
                }
            });
        let used_v = used_fn.call(scope, global.into(), &[el, kv.into(), lfn]);
        if let Some(uv) = used_v.filter(|v| !v.is_null_or_undefined()) {
            let raw_used = uv
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if let Some(px_str) = raw_used.strip_suffix("px")
                && let (Ok(px), Some(z)) = (
                    px_str.parse::<f64>(),
                    rendered_raw_prop(scope, snapshot, "_zoom_accum")
                        .and_then(|s| s.parse::<f64>().ok())
                        .filter(|z| z.is_finite() && *z > 0.0 && (*z - 1.0).abs() > 1e-6),
                )
            {
                return super::computed_style_proxy::unzoom_used_size(
                    scope, snapshot, used_kebab, px, z,
                );
            }
            return raw_used;
        }
    }

    if pseudo_ref.is_none() {
        let inline_val = read_inline_prop(scope, target, &kebab);
        if !inline_val.is_empty() && !is_css_wide_kw(&inline_val) && !is_rebuilt_shorthand(&kebab) {
            if kebab == "line-height"
                && let Ok(n) = inline_val.trim().parse::<f64>()
                && n.is_finite()
                && n >= 0.0
            {
                let fs = lookup_prop(scope, global, ctx, "font-size")
                    .strip_suffix("px")
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(16.0);
                let px = ((n * fs) * 1000.0).round() / 1000.0;
                return if px.fract() == 0.0 {
                    format!("{}px", px as i64)
                } else {
                    format!("{px}px")
                };
            }
            if is_computed_color_prop(&kebab)
                && let Some(painted) = css_computed_color(&inline_val)
            {
                return painted;
            }
            if let Some(folded) = css_computed_keyword(&kebab, &inline_val) {
                return folded;
            }
            let caret_auto = kebab == "caret-color"
                && matches!(
                    inline_val.trim().to_ascii_lowercase().as_str(),
                    "auto" | "currentcolor"
                );
            if !caret_auto {
                return inline_val;
            }
        }
    }

    if pseudo_ref.is_some() {
        if matches!(
            kebab.as_str(),
            "width" | "inline-size" | "height" | "block-size"
        ) {
            return "auto".to_string();
        }
    } else if let Some(dim) = dimension_for(scope, el, &kebab) {
        return dim;
    }

    if CURRENTCOLOR_PROPS.contains(&kebab.as_str()) {
        if let Some(specified) = inline_non_wide(scope, target, pseudo_ref, &kebab) {
            let low = specified.trim().to_ascii_lowercase();
            if low != "currentcolor" && !(kebab == "caret-color" && low == "auto") {
                return css_computed_color(&specified).unwrap_or(specified);
            }
        }
        return lookup_prop(scope, global, ctx, "color");
    }

    if kebab == "margin" || kebab == "padding" {
        let c = lookup_sides4(scope, global, ctx, &kebab);
        if !c.is_empty() {
            return c;
        }
    }

    if matches!(
        kebab.as_str(),
        "border-top" | "border-right" | "border-bottom" | "border-left"
    ) && let Some(v) = lookup_edge_tri(scope, global, ctx, &kebab)
    {
        return v;
    }

    if kebab == "border-width" || kebab == "border-style" || kebab == "border-color" {
        let suf = &kebab["border-".len()..];
        let t = lookup_prop(scope, global, ctx, &format!("border-top-{suf}"));
        let r = lookup_prop(scope, global, ctx, &format!("border-right-{suf}"));
        let b = lookup_prop(scope, global, ctx, &format!("border-bottom-{suf}"));
        let l = lookup_prop(scope, global, ctx, &format!("border-left-{suf}"));
        let c = css_collapse4(&t, &r, &b, &l);
        if !c.is_empty() {
            return c;
        }
    }

    if kebab == "border" {
        let t = lookup_edge_tri(scope, global, ctx, "border-top").unwrap_or_default();
        let r = lookup_edge_tri(scope, global, ctx, "border-right").unwrap_or_default();
        let b = lookup_edge_tri(scope, global, ctx, "border-bottom").unwrap_or_default();
        let l = lookup_edge_tri(scope, global, ctx, "border-left").unwrap_or_default();
        return if !t.is_empty() && t == r && t == b && t == l {
            t
        } else {
            String::new()
        };
    }

    if kebab == "font" {
        let style = lookup_prop(scope, global, ctx, "font-style");
        let variant = lookup_prop(scope, global, ctx, "font-variant");
        let weight = lookup_prop(scope, global, ctx, "font-weight");
        let stretch = lookup_prop(scope, global, ctx, "font-stretch");
        let size = lookup_prop(scope, global, ctx, "font-size");
        let lh = lookup_prop(scope, global, ctx, "line-height");
        let family = lookup_prop(scope, global, ctx, "font-family");
        if !size.is_empty() && !family.is_empty() {
            let mut bits = Vec::new();
            if !style.is_empty() && style != "normal" {
                bits.push(style);
            }
            if !variant.is_empty() && variant != "normal" {
                bits.push(variant);
            }
            if !weight.is_empty() && weight != "400" && weight != "normal" {
                bits.push(weight);
            }
            if !stretch.is_empty() && stretch != "100%" && stretch != "normal" {
                bits.push(stretch);
            }
            bits.push(if !lh.is_empty() && lh != "normal" {
                format!("{size} / {lh}")
            } else {
                size
            });
            bits.push(family);
            return bits.join(" ");
        }
    }

    if kebab == "flex"
        && let Some([g, s, b]) = lookup_all(
            scope,
            global,
            ctx,
            ["flex-grow", "flex-shrink", "flex-basis"],
        )
    {
        return format!("{g} {s} {b}");
    }

    if kebab == "flex-flow"
        && let Some([d, w]) = lookup_all(scope, global, ctx, ["flex-direction", "flex-wrap"])
    {
        return format!("{d} {w}");
    }

    if kebab == "list-style"
        && let Some([t, p, i]) = lookup_all(
            scope,
            global,
            ctx,
            ["list-style-type", "list-style-position", "list-style-image"],
        )
    {
        return format!("{p} {i} {t}");
    }

    if kebab == "background"
        && let Some([c, img, rep, att, pos, size, origin, clip]) = lookup_all(
            scope,
            global,
            ctx,
            [
                "background-color",
                "background-image",
                "background-repeat",
                "background-attachment",
                "background-position",
                "background-size",
                "background-origin",
                "background-clip",
            ],
        )
    {
        return format!("{c} {img} {rep} {att} {pos} / {size} {origin} {clip}");
    }

    if kebab == "animation"
        && let Some([dur, ease, delay, iter, dir, fill, play, name]) = lookup_all(
            scope,
            global,
            ctx,
            [
                "animation-duration",
                "animation-timing-function",
                "animation-delay",
                "animation-iteration-count",
                "animation-direction",
                "animation-fill-mode",
                "animation-play-state",
                "animation-name",
            ],
        )
    {
        return css_animation_shorthand(&dur, &ease, &delay, &iter, &dir, &fill, &play, &name);
    }

    if kebab == "transition"
        && let Some([prop, dur, ease, delay, behavior]) = lookup_all(
            scope,
            global,
            ctx,
            [
                "transition-property",
                "transition-duration",
                "transition-timing-function",
                "transition-delay",
                "transition-behavior",
            ],
        )
    {
        return css_transition_shorthand(&prop, &dur, &ease, &delay, &behavior);
    }

    if let Some((a_nm, b_nm)) = match kebab.as_str() {
        "margin-block" => Some(("margin-block-start", "margin-block-end")),
        "margin-inline" => Some(("margin-inline-start", "margin-inline-end")),
        "padding-block" => Some(("padding-block-start", "padding-block-end")),
        "padding-inline" => Some(("padding-inline-start", "padding-inline-end")),
        "inset-block" => Some(("top", "bottom")),
        "inset-inline" => Some(("left", "right")),
        _ => None,
    } {
        let a = lookup_prop(scope, global, ctx, a_nm);
        let b = lookup_prop(scope, global, ctx, b_nm);
        return css_pair(&a, &b);
    }

    if kebab == "inset" {
        return lookup_sides4(scope, global, ctx, "");
    }

    if let Some(rest) =
        lookup_more_shorthands(scope, global, ctx, target, pseudo_ref, snapshot, &kebab)
    {
        return rest;
    }

    if kebab == "perspective-origin"
        && let Some(el_o) = as_obj(el).filter(|_| !el.is_null_or_undefined())
        && let Some(nid_v) = crate::dom_wrapper::dom_node_nid_opt(scope, el_o)
    {
        let nid = nid_v.int32_value(scope).unwrap_or(0);
        let geom_opt = perspective_origin_local_wh(scope, global, nid);
        if let Some((w, h)) = geom_opt {
            let fmt = |n: f64| {
                let r = ((n * 100.0) + 0.5).floor() / 100.0;
                let rnd = (r + 0.5).floor();
                if (r - rnd).abs() < 1e-6 {
                    format!("{}", rnd as i64)
                } else {
                    format!("{r}")
                }
            };
            return format!("{}px {}px", fmt(w / 2.0), fmt(h / 2.0));
        }
    }

    if kebab == "display"
        && let Some(eo) = as_obj(el)
        && get_prop(scope, eo, "tagName").is_some_and(|v| v.to_rust_string_lossy(scope) == "LI")
    {
        return "list-item".to_string();
    }
    if let Some(d) = default_kebab(raw_prop) {
        return d.to_string();
    }
    if let Some(d) = default_kebab(&kebab) {
        return d.to_string();
    }
    if let Some(cp_fn) = prop_fn(scope, global, "__customPropInitial") {
        let kv = v8_str(scope, &kebab);
        if let Some(cv) = cp_fn
            .call(scope, global.into(), &[kv.into()])
            .filter(|v| !v.is_null_or_undefined())
        {
            return cv
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
        }
    }
    String::new()
}

fn lookup_more_shorthands(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    target: Local<'_, v8::Object>,
    pseudo_ref: Option<&str>,
    snapshot: Local<'_, v8::Object>,
    kebab: &str,
) -> Option<String> {
    if matches!(
        kebab,
        "border-block-start" | "border-block-end" | "border-inline-start" | "border-inline-end"
    ) {
        let shared_nm = if kebab.contains("block") {
            "border-block"
        } else {
            "border-inline"
        };
        for nm in [kebab, shared_nm] {
            if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, nm) {
                let (w, s, c) = parse_border_edge(&spec);
                if !w.is_empty() && !s.is_empty() && !c.is_empty() {
                    return Some(format!("{w} {s} {c}"));
                }
            }
        }
        return lookup_edge_tri(scope, global, ctx, kebab);
    }

    if kebab == "border-block" || kebab == "border-inline" {
        if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, kebab) {
            let (w, s, c) = parse_border_edge(&spec);
            if !w.is_empty() && !s.is_empty() && !c.is_empty() {
                return Some(format!("{w} {s} {c}"));
            }
        }
        let axis = if kebab.ends_with("block") {
            "block"
        } else {
            "inline"
        };
        let a = lookup_prop(scope, global, ctx, &format!("border-{axis}-start"));
        let b = lookup_prop(scope, global, ctx, &format!("border-{axis}-end"));
        return Some(if !a.is_empty() && a == b {
            a
        } else {
            String::new()
        });
    }

    if kebab == "column-rule" || kebab == "row-rule" {
        let (mut width, mut style, mut color) = inline_non_wide(scope, target, pseudo_ref, kebab)
            .map(|spec| parse_border_edge(&spec))
            .unwrap_or_default();
        fill_prop(&mut width, scope, global, ctx, &format!("{kebab}-width"));
        fill_prop(&mut style, scope, global, ctx, &format!("{kebab}-style"));
        fill_prop(&mut color, scope, global, ctx, &format!("{kebab}-color"));
        if !width.is_empty() && !color.is_empty() {
            return Some(if !style.is_empty() && style != "none" {
                format!("{width} {style} {color}")
            } else {
                format!("{width} {color}")
            });
        }
        return None;
    }

    if kebab == "scroll-margin" || kebab == "scroll-padding" {
        if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, kebab)
            && let Some(sides) = css_expand4(&spec)
        {
            return Some(css_collapse4(&sides[0], &sides[1], &sides[2], &sides[3]));
        }
        return Some(lookup_sides4(scope, global, ctx, kebab));
    }

    if kebab == "text-emphasis" {
        let (mut style, mut color) = (String::new(), String::new());
        if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, kebab) {
            let mut parts = Vec::new();
            for p in spec.split_whitespace() {
                let low = p.to_ascii_lowercase();
                if EMPHASIS_KW.contains(&low.as_str()) {
                    parts.push(low);
                } else {
                    color = css_computed_color(p).unwrap_or_else(|| p.to_string());
                }
            }
            style = emphasis_style(&parts.join(" "));
        }
        if style.is_empty() {
            style = emphasis_style(&lookup_prop(scope, global, ctx, "text-emphasis-style"));
        }
        fill_prop(&mut color, scope, global, ctx, "text-emphasis-color");
        return (!style.is_empty() && !color.is_empty()).then(|| format!("{style} {color}"));
    }

    if kebab == "text-wrap" {
        let (mut mode, mut tws) = (String::new(), String::new());
        if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, kebab) {
            for p in spec.to_ascii_lowercase().split_whitespace() {
                if p == "wrap" || p == "nowrap" {
                    mode = p.to_string();
                } else if matches!(p, "auto" | "balance" | "pretty" | "stable") {
                    tws = p.to_string();
                }
            }
        }
        fill_prop(&mut mode, scope, global, ctx, "text-wrap-mode");
        fill_prop(&mut tws, scope, global, ctx, "text-wrap-style");
        if !tws.is_empty() && tws != "auto" {
            return Some(tws);
        }
        return (!mode.is_empty()).then_some(mode);
    }

    if kebab == "columns" {
        if rendered_own_prop(scope, snapshot, "column-width").is_none()
            && let Some(spec) = inline_non_wide(scope, target, pseudo_ref, kebab)
        {
            let (w, c) = parse_columns(&spec);
            return Some(columns_string(&w, &c));
        }
        let w = lookup_prop(scope, global, ctx, "column-width");
        let c = lookup_prop(scope, global, ctx, "column-count");
        return Some(columns_string(&w, &c));
    }

    if kebab == "font-synthesis" {
        if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, kebab) {
            let low = spec.trim().to_ascii_lowercase();
            if low == "none" {
                return Some("none".to_string());
            }
            let on: HashSet<&str> = low.split_whitespace().collect();
            let bit = |k: &str| if on.contains(k) { "auto" } else { "none" };
            return Some(font_synthesis_bits(
                bit("weight"),
                bit("style"),
                bit("small-caps"),
            ));
        }
        let w = lookup_prop(scope, global, ctx, "font-synthesis-weight");
        let s = lookup_prop(scope, global, ctx, "font-synthesis-style");
        let sc = lookup_prop(scope, global, ctx, "font-synthesis-small-caps");
        return Some(font_synthesis_bits(&w, &s, &sc));
    }

    if kebab == "-webkit-text-stroke" {
        let (mut width, mut color) = (String::new(), String::new());
        if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, kebab) {
            for p in spec.split_whitespace() {
                let low = p.to_ascii_lowercase();
                if let Some(w) = match low.as_str() {
                    "thin" => Some("1px"),
                    "medium" => Some("3px"),
                    "thick" => Some("5px"),
                    _ => None,
                } {
                    width = w.to_string();
                } else if is_len_unit_tok(&low) {
                    width = if low == "0" {
                        "0px".to_string()
                    } else {
                        p.to_string()
                    };
                } else {
                    color = css_computed_color(p).unwrap_or_else(|| p.to_string());
                }
            }
        }
        fill_prop(&mut width, scope, global, ctx, "-webkit-text-stroke-width");
        fill_prop(&mut color, scope, global, ctx, "-webkit-text-stroke-color");
        return (!width.is_empty() && !color.is_empty()).then(|| format!("{width} {color}"));
    }

    if kebab == "offset" {
        return lookup_all(
            scope,
            global,
            ctx,
            ["offset-path", "offset-distance", "offset-rotate"],
        )
        .map(|[path, dist, rot]| format!("{path} {dist} {rot}"));
    }

    if kebab == "mask" || kebab == "-webkit-mask" {
        let img = lookup_prop(
            scope,
            global,
            ctx,
            if kebab == "mask" {
                "mask-image"
            } else {
                "-webkit-mask-image"
            },
        );
        return Some(if img.is_empty() || img == "none" {
            "none".to_string()
        } else {
            img
        });
    }

    if kebab == "text-decoration" {
        let (mut style, mut color, mut thick) = inline_non_wide(scope, target, pseudo_ref, kebab)
            .map(|spec| {
                let (_, ps, pc, pt) = parse_text_decoration(&spec);
                (ps, pc, pt)
            })
            .unwrap_or_default();
        if style.is_empty() {
            style = lookup_prop(scope, global, ctx, "text-decoration-style").to_ascii_lowercase();
        }
        if color.is_empty() {
            if let Some(sc) = rendered_own_prop(scope, snapshot, "text-decoration-color") {
                color = sc;
            } else if let Some(c) =
                inline_non_wide(scope, target, pseudo_ref, "text-decoration-color")
                    .filter(|c| !c.eq_ignore_ascii_case("currentcolor"))
            {
                color = css_computed_color(&c).unwrap_or(c);
            }
        }
        fill_prop(&mut thick, scope, global, ctx, "text-decoration-thickness");
        let line = lookup_prop(scope, global, ctx, "text-decoration-line");
        let mut bits = Vec::new();
        if !line.is_empty() && line != "none" {
            bits.push(line);
        }
        if !style.is_empty() && style != "solid" {
            bits.push(style);
        }
        if !color.is_empty() {
            bits.push(color);
        }
        if !thick.is_empty() && !thick.eq_ignore_ascii_case("auto") {
            bits.push(if thick == "0" {
                "0px".to_string()
            } else {
                thick
            });
        }
        return Some(if bits.is_empty() {
            "none".to_string()
        } else {
            bits.join(" ")
        });
    }

    if kebab == "gap" {
        return lookup_all(scope, global, ctx, ["row-gap", "column-gap"])
            .map(|[row, col]| css_pair(&row, &col));
    }

    if kebab == "grid-area" {
        let rs = lookup_prop(scope, global, ctx, "grid-row-start");
        let cs = lookup_prop(scope, global, ctx, "grid-column-start");
        let re = lookup_prop(scope, global, ctx, "grid-row-end");
        let ce = lookup_prop(scope, global, ctx, "grid-column-end");
        if rs.is_empty() || cs.is_empty() || re.is_empty() || ce.is_empty() {
            return Some("auto".to_string());
        }
        let starts_num = rs
            .strip_prefix('-')
            .unwrap_or(&rs)
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_digit());
        if rs == cs && cs == re && re == ce && rs != "auto" && !rs.contains(' ') && !starts_num {
            return Some(rs);
        }
        let mut parts = vec![rs, cs, re, ce];
        while parts.len() > 1 && parts.last().is_some_and(|s| s == "auto") {
            parts.pop();
        }
        return Some(parts.join(" / "));
    }

    if kebab == "grid" {
        return lookup_all(
            scope,
            global,
            ctx,
            [
                "grid-template-rows",
                "grid-template-columns",
                "grid-template-areas",
                "grid-auto-flow",
                "grid-auto-rows",
                "grid-auto-columns",
            ],
        )
        .map(|parts| parts.join(" / "));
    }

    if let Some((a_nm, j_nm)) = match kebab {
        "place-content" => Some(("align-content", "justify-content")),
        "place-items" => Some(("align-items", "justify-items")),
        "place-self" => Some(("align-self", "justify-self")),
        _ => None,
    } {
        return lookup_all(scope, global, ctx, [a_nm, j_nm]).map(|[a, j]| css_pair(&a, &j));
    }

    if kebab == "border-image" {
        let src = lookup_prop(scope, global, ctx, "border-image-source");
        if src.is_empty() || src == "none" {
            return Some("none".to_string());
        }
        return None;
    }

    if kebab == "marker" {
        return lookup_all(
            scope,
            global,
            ctx,
            ["marker-start", "marker-mid", "marker-end"],
        )
        .map(|[s, m, e]| if s == m && m == e { s } else { String::new() });
    }

    if kebab == "outline" {
        if rendered_own_prop(scope, snapshot, "outline-style").is_none()
            && let Some(spec) = inline_non_wide(scope, target, pseudo_ref, "outline")
        {
            let (mut width, mut style, mut color) = parse_border_edge(&spec);
            fill_prop(&mut color, scope, global, ctx, "outline-color");
            fill_prop(&mut style, scope, global, ctx, "outline-style");
            fill_prop(&mut width, scope, global, ctx, "outline-width");
            if !color.is_empty() && !style.is_empty() && !width.is_empty() {
                return Some(format!("{color} {style} {width}"));
            }
        }
        return lookup_all(
            scope,
            global,
            ctx,
            ["outline-color", "outline-style", "outline-width"],
        )
        .map(|[c, s, w]| format!("{c} {s} {w}"));
    }

    if let Some((a_nm, b_nm)) = match kebab {
        "border-block-width" => Some(("border-block-start-width", "border-block-end-width")),
        "border-block-style" => Some(("border-block-start-style", "border-block-end-style")),
        "border-block-color" => Some(("border-block-start-color", "border-block-end-color")),
        "border-inline-width" => Some(("border-inline-start-width", "border-inline-end-width")),
        "border-inline-style" => Some(("border-inline-start-style", "border-inline-end-style")),
        "border-inline-color" => Some(("border-inline-start-color", "border-inline-end-color")),
        "scroll-margin-block" => Some(("scroll-margin-block-start", "scroll-margin-block-end")),
        "scroll-margin-inline" => Some(("scroll-margin-inline-start", "scroll-margin-inline-end")),
        "scroll-padding-block" => Some(("scroll-padding-block-start", "scroll-padding-block-end")),
        "scroll-padding-inline" => {
            Some(("scroll-padding-inline-start", "scroll-padding-inline-end"))
        }
        "animation-range" => Some(("animation-range-start", "animation-range-end")),
        "interest-delay" => Some(("interest-delay-start", "interest-delay-end")),
        _ => None,
    } {
        return lookup_all(scope, global, ctx, [a_nm, b_nm]).map(|[a, b]| css_pair(&a, &b));
    }

    if let Some(alias) = match kebab {
        "grid-column-gap" => Some("column-gap"),
        "grid-row-gap" => Some("row-gap"),
        "grid-gap" => Some("gap"),
        "page-break-after" => Some("break-after"),
        "page-break-before" => Some("break-before"),
        "page-break-inside" => Some("break-inside"),
        "word-wrap" => Some("overflow-wrap"),
        "rule" => Some("column-rule"),
        "rule-break" => Some("column-rule-break"),
        "rule-color" => Some("column-rule-color"),
        "rule-style" => Some("column-rule-style"),
        "rule-width" => Some("column-rule-width"),
        "rule-visibility-items" => Some("column-rule-visibility-items"),
        _ => None,
    } {
        let v = lookup_prop(scope, global, ctx, alias);
        return (!v.is_empty()).then_some(v);
    }

    if kebab == "text-box" {
        let tr = lookup_prop(scope, global, ctx, "text-box-trim");
        let ed = lookup_prop(scope, global, ctx, "text-box-edge");
        if (tr.is_empty() || tr == "none") && (ed.is_empty() || ed == "auto") {
            return Some("normal".to_string());
        }
        return Some(format!("{tr} {ed}").trim().to_string());
    }
    if kebab == "container" {
        let nm = lookup_prop(scope, global, ctx, "container-name");
        let tp = lookup_prop(scope, global, ctx, "container-type");
        if tp.is_empty() || tp == "normal" {
            return Some(if nm.is_empty() {
                "none".to_string()
            } else {
                nm
            });
        }
        return Some(format!(
            "{} / {tp}",
            if nm.is_empty() { "none" } else { &nm }
        ));
    }
    if kebab == "grid-template" {
        let r = lookup_prop(scope, global, ctx, "grid-template-rows");
        let c = lookup_prop(scope, global, ctx, "grid-template-columns");
        let a = lookup_prop(scope, global, ctx, "grid-template-areas");
        if (r.is_empty() || r == "none")
            && (c.is_empty() || c == "none")
            && (a.is_empty() || a == "none")
        {
            return Some("none".to_string());
        }
        return Some(format!("{r} / {c}"));
    }
    if kebab == "scroll-timeline" || kebab == "view-timeline" {
        let nm = lookup_prop(scope, global, ctx, &format!("{kebab}-name"));
        let ax = lookup_prop(scope, global, ctx, &format!("{kebab}-axis"));
        if ax.is_empty() || ax == "block" {
            return Some(if nm.is_empty() {
                "none".to_string()
            } else {
                nm
            });
        }
        return Some(format!("{nm} {ax}"));
    }
    if kebab == "position-try" {
        let ord = lookup_prop(scope, global, ctx, "position-try-order");
        let fb = lookup_prop(scope, global, ctx, "position-try-fallbacks");
        if ord.is_empty() || ord == "normal" {
            return Some(if fb.is_empty() {
                "none".to_string()
            } else {
                fb
            });
        }
        return Some(format!("{ord} {fb}"));
    }
    if matches!(
        kebab,
        "column-rule-inset"
            | "column-rule-inset-cap"
            | "column-rule-inset-end"
            | "column-rule-inset-junction"
            | "column-rule-inset-start"
            | "row-rule-inset"
            | "row-rule-inset-cap"
            | "row-rule-inset-end"
            | "row-rule-inset-junction"
            | "row-rule-inset-start"
            | "rule-inset"
            | "rule-inset-cap"
            | "rule-inset-end"
            | "rule-inset-junction"
            | "rule-inset-start"
    ) {
        return Some("0px".to_string());
    }
    if matches!(
        kebab,
        "corner-shape"
            | "corner-top-shape"
            | "corner-right-shape"
            | "corner-bottom-shape"
            | "corner-left-shape"
            | "corner-block-start-shape"
            | "corner-block-end-shape"
            | "corner-inline-start-shape"
            | "corner-inline-end-shape"
    ) {
        return Some("round".to_string());
    }
    match kebab {
        "timeline-trigger" => return Some("none".to_string()),
        "timeline-trigger-activation-range" | "timeline-trigger-active-range" => {
            return Some("normal".to_string());
        }
        "size" | "page" => return Some("auto".to_string()),
        "page-margin-safety" => return Some("0px".to_string()),
        "page-orientation" => return Some("upright".to_string()),
        _ => {}
    }

    None
}
