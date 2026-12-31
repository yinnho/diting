//! Shared observer pass caches, epoch stamps, and internal signal-only MO
//! helpers (P0-2: Observer De-amplification for MO / IO / RO / MQL).

use crate::webidl::core::v8_util::{istr, priv_call, priv_key, set_prop_str};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use v8::Local;

/// Fast non-cryptographic integer/tuple hasher for per-frame observer caches.
#[derive(Default)]
pub(crate) struct FxHasher(u64);

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517cc1b727220a95);
        }
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517cc1b727220a95);
    }
    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.write_u32(i as u32);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517cc1b727220a95);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

pub(crate) type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

use crate::webidl::cssom::font_presence::display_none_rust;
use crate::webidl::dom::domcore_elem_box::{
    is_viewport_root, query_client_offset_geom, query_node_css_zoom,
};
use crate::webidl::dom::domcore_node::nid_i32;
use crate::webidl::dom::intersection_geom::{
    ClipBox, cs_str, flat_tree_parent, implicit_root_viewport, parse_margin_px, rect_nums,
    snap_margin_collapse,
};
use crate::webidl::dom::intersection_proj::has_degenerate_3d_transform_from_cs;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};

// ---------------------------------------------------------------------------
// 1. MutationObserver record builder & signal-only / full-observer helpers
// ---------------------------------------------------------------------------

/// Build JS `MutationRecord`s directly from Rust [`crate::layout_host::DomMoRecord`]s
/// with zero JSON serialization or intermediate V8 payload objects.
pub(crate) fn mo_build_records_typed<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    records: &[crate::layout_host::DomMoRecord],
    cache: &mut HashMap<(u64, Option<String>), Local<'s, v8::Value>>,
) -> Local<'s, v8::Array> {
    let out = v8::Array::new(scope, records.len() as i32);
    for (i, r) in records.iter().enumerate() {
        let key = (r.seq, r.eff_old.clone());
        let rec = if let Some(&hit) = cache.get(&key) {
            hit
        } else {
            let init = v8::Object::new(scope);
            set_prop_str(scope, init, "type", r.kind);
            let tgt_nid: Local<v8::Value> = v8::Integer::new(scope, r.target).into();
            let tgt = crate::webidl::dom::domcore_node::wrap_node(scope, global, tgt_nid);
            let tgt_v = if !tgt.is_null_or_undefined() && tgt.boolean_value(scope) {
                tgt
            } else {
                v8::null(scope).into()
            };
            set_prop(scope, init, "target", tgt_v);

            for (nids, dst_k) in [(&r.added, "addedNodes"), (&r.removed, "removedNodes")] {
                let wrapped = v8::Array::new(scope, 0);
                let mut wi = 0u32;
                for &nid in nids {
                    let nv: Local<v8::Value> = v8::Integer::new(scope, nid).into();
                    let w = crate::webidl::dom::domcore_node::wrap_node(scope, global, nv);
                    if !w.is_null_or_undefined() && w.boolean_value(scope) {
                        wrapped.set_index(scope, wi, w);
                        wi += 1;
                    }
                }
                let nl = priv_call(scope, global, b"diting#g:mkNodeList", &[wrapped.into()])
                    .unwrap_or(wrapped.into());
                set_prop(scope, init, dst_k, nl);
            }

            let attr_v: Local<v8::Value> = match &r.attr_name {
                Some(a) if !a.is_empty() => v8_str(scope, a).into(),
                _ => v8::null(scope).into(),
            };
            set_prop(scope, init, "attributeName", attr_v);

            let ns_v: Local<v8::Value> = match &r.attr_ns {
                Some(ns) if !ns.is_empty() => v8_str(scope, ns).into(),
                _ => v8::null(scope).into(),
            };
            set_prop(scope, init, "attributeNamespace", ns_v);

            let old_out: Local<v8::Value> = match &r.eff_old {
                Some(o) => v8_str(scope, o).into(),
                None => v8::null(scope).into(),
            };
            set_prop(scope, init, "oldValue", old_out);

            for (sib_opt, dst_k) in [(r.prev, "previousSibling"), (r.next, "nextSibling")] {
                let sib: Local<v8::Value> = sib_opt
                    .map(|nid| {
                        let nv: Local<v8::Value> = v8::Integer::new(scope, nid).into();
                        crate::webidl::dom::domcore_node::wrap_node(scope, global, nv)
                    })
                    .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                    .unwrap_or_else(|| v8::null(scope).into());
                set_prop(scope, init, dst_k, sib);
            }

            let built = priv_call(scope, global, b"diting#g:mkMutationRecord", &[init.into()])
                .unwrap_or(init.into());
            cache.insert(key, built);
            built
        };
        out.set_index(scope, i as u32, rec);
    }
    out
}

pub(crate) fn mo_is_signal_only(
    scope: &mut v8::PinScope<'_, '_>,
    mo: Local<'_, v8::Object>,
) -> bool {
    let pk = priv_key(scope, "diting.mo.signalOnly");
    mo.get_private(scope, pk)
        .is_some_and(|v| v.boolean_value(scope))
}

pub(crate) fn mo_full_set_update(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    moid: Local<'_, v8::Value>,
    add_full: bool,
) {
    let pk = priv_key(scope, "diting.mo.fullIds");
    let set = match global
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        Some(s) => s,
        None => {
            if !add_full {
                return;
            }
            let s = v8::Set::new(scope);
            let _ = global.set_private(scope, pk, s.into());
            s
        }
    };
    if add_full {
        let _ = set.add(scope, moid);
    } else {
        let _ = set.delete(scope, moid);
    }
}

pub(crate) fn mo_has_full_observers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    let pk = priv_key(scope, "diting.mo.fullIds");
    global
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .is_some_and(|s| s.size() > 0)
}

// ---------------------------------------------------------------------------
// 2. Geometry epoch stamps & document-membership / clock helpers
// ---------------------------------------------------------------------------

fn raw_geom_stamp(scope: &mut v8::PinScope<'_, '_>) -> String {
    crate::layout_host::with_layout_host(scope, |h| h.observer_geom_stamp()).unwrap_or_default()
}

pub(crate) fn current_io_stamp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> String {
    if has_live_waapi_animations(scope, global) || crate::document::has_active_css_animations(scope)
    {
        return String::new();
    }
    let base = raw_geom_stamp(scope);
    if base.is_empty() {
        return String::new();
    }
    // `base` (`observer_geom_stamp`) already tracks main-doc `layout_epoch`,
    // `layout_rev`, `scroll_gen`, root scroll, and viewport; `we`/`wse` track
    // all iframe/non-main DOM/style/attr/text/interaction/stylesheet mutations
    // without spuriously bumping on GC `bulk_free` or detached `cloneNode`.
    let (we, wse) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
        (h.0.within_epoch(), h.0.within_stylesheet_epoch())
    })
    .unwrap_or((0, 0));
    let core_ep = crate::dom_core::with_dom_core_ref(scope, |c| c.mutation_epoch()).unwrap_or(0);
    let iwk = istr(scope, b"innerWidth");
    let ihk = istr(scope, b"innerHeight");
    let iw = global
        .get(scope, iwk.into())
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
        .to_bits();
    let ih = global
        .get(scope, ihk.into())
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
        .to_bits();
    format!("{base}:{we}:{wse}:{core_ep}:{iw}:{ih}")
}

/// Geometry + `devicePixelRatio` stamp for `ResizeObserver` clean-frame skip
/// (covers both main-document and iframe targets including `devicePixelContentBoxSize`).
pub(crate) fn current_ro_stamp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> String {
    let base = current_io_stamp(scope, global);
    if base.is_empty() {
        return String::new();
    }
    let dpr_k = istr(scope, b"devicePixelRatio");
    let dpr = global
        .get(scope, dpr_k.into())
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(1.0)
        .to_bits();
    format!("{base}:{dpr}")
}

pub(crate) fn is_node_in_other_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> bool {
    if let Some(nid) = nid_i32(scope, node)
        && crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(nid)) == Some(true)
    {
        return false;
    }
    let Some(main_doc) = get_prop(scope, global, "document") else {
        return false;
    };
    let nt = get_prop(scope, node, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 9 {
        return !node.strict_equals(main_doc);
    }
    get_prop(scope, node, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .is_some_and(|od| !od.strict_equals(main_doc))
}

pub(crate) fn perf_now_ms(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    get_prop(scope, global, "performance")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
}

pub(crate) fn compute_ancestor_clip_box(
    cb: &ClipBox,
    cp_bbox: Option<(f64, f64, f64, f64)>,
    scroll_margin: &str,
    has_nonzero_sm: bool,
) -> (f64, f64, f64, f64) {
    let (mut cx0, mut cy0, mut cx1, mut cy1) = (
        if cb.ox_clips { cb.x } else { f64::NEG_INFINITY },
        if cb.oy_clips { cb.y } else { f64::NEG_INFINITY },
        if cb.ox_clips {
            cb.x + cb.w
        } else {
            f64::INFINITY
        },
        if cb.oy_clips {
            cb.y + cb.h
        } else {
            f64::INFINITY
        },
    );
    if let Some((px0, py0, px1, py1)) = cp_bbox {
        cx0 = cx0.max(px0);
        cy0 = cy0.max(py0);
        cx1 = cx1.min(px1);
        cy1 = cy1.min(py1);
    }
    if cb.is_scroll_container && has_nonzero_sm {
        let (smt, smr, smb, sml) = parse_margin_px(scroll_margin, cb.w, cb.h);
        if cx0.is_finite() {
            let (nx0, nx1) = snap_margin_collapse(cx0 - sml, cx1 + smr);
            cx0 = nx0;
            cx1 = nx1;
        }
        if cy0.is_finite() {
            let (ny0, ny1) = snap_margin_collapse(cy0 - smt, cy1 + smb);
            cy0 = ny0;
            cy1 = ny1;
        }
    }
    (cx0, cy0, cx1, cy1)
}

// ---------------------------------------------------------------------------
// 3. Shared IntersectionObserver pass cache
// ---------------------------------------------------------------------------

pub(crate) type Rect4 = (f64, f64, f64, f64);
pub(crate) type AncestorClipEval = (bool, Option<ClipBox>, Option<Rect4>);

#[derive(Clone)]
pub(crate) struct TargetStyleEval {
    pub deg_3d: bool,
    pub pos_fixed: bool,
    pub clip_path: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) struct FrameCsCache {
    pub cb_l: f64,
    pub cb_t: f64,
    pub mat4: Option<[f64; 16]>,
    pub origin: (f64, f64),
    pub clip_path: Option<Rect4>,
}

pub(crate) fn has_live_waapi_animations(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    let k = priv_key(scope, "diting:anim_ctx");
    global
        .get_private(scope, k)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|actx| actx.get_index(scope, 5))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .is_some_and(|live| live.length() > 0)
}

#[inline]
fn pos_kind_from_str(pos: &str) -> u8 {
    match pos {
        "absolute" => 1,
        "fixed" => 2,
        _ => 0,
    }
}

fn doc_cache_key(scope: &mut v8::PinScope<'_, '_>, doc: Local<'_, v8::Object>) -> Option<i32> {
    if let Some(id) = nid_i32(scope, doc)
        && id >= 0
    {
        return Some(id);
    }
    get_prop(scope, doc, "_root")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|r| nid_i32(scope, r))
        .filter(|&id| id >= 0)
}

fn is_definitely_non_degenerate_transform(tf: &str) -> bool {
    let t = tf.trim();
    if t.eq_ignore_ascii_case("none") {
        return true;
    }
    let Some(inner) = t.strip_prefix("matrix(").and_then(|s| s.strip_suffix(')')) else {
        return false;
    };
    let mut parts = inner.split(',');
    let (Some(a), Some(b), Some(c), Some(d), Some(tx), Some(ty)) = (
        parts.next().and_then(|s| s.trim().parse::<f64>().ok()),
        parts.next().and_then(|s| s.trim().parse::<f64>().ok()),
        parts.next().and_then(|s| s.trim().parse::<f64>().ok()),
        parts.next().and_then(|s| s.trim().parse::<f64>().ok()),
        parts.next().and_then(|s| s.trim().parse::<f64>().ok()),
        parts.next().and_then(|s| s.trim().parse::<f64>().ok()),
    ) else {
        return false;
    };
    parts.next().is_none()
        && [a, b, c, d, tx, ty].iter().all(|v| v.is_finite())
        && (a * d - b * c).abs() > 1e-4
}

/// Evaluate one ancestor element's degenerate-3D / overflow-clip / clip-path
/// state using a direct `LayoutStyleHost::io_style_props` read (falling back to a
/// single `getComputedStyle(anc)` call for detached/iframe/3D/animated nodes),
/// skipping `getBoundingClientRect()` completely when `!ox_clips && !oy_clips`
/// and there is no `clip-path`.
pub(crate) fn eval_ancestor_clip_uncached(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    anc: Local<'_, v8::Object>,
    bcr_cache: Option<&mut FxMap<i32, Rect4>>,
    pos_cache: Option<&mut FxMap<i32, u8>>,
) -> AncestorClipEval {
    let anc_nid = nid_i32(scope, anc);
    let io_props = if !has_live_waapi_animations(scope, global)
        && !crate::document::has_active_css_animations(scope)
    {
        anc_nid.and_then(|id| {
            crate::layout_host::with_layout_host(scope, |h| h.io_style_props(id)).flatten()
        })
    } else {
        None
    };
    let (pos_kind, ox, oy, cp_raw, ocm_raw, cs_opt) = match io_props {
        Some(p) if is_definitely_non_degenerate_transform(&p.transform) => (
            pos_kind_from_str(&p.position),
            p.overflow_x,
            p.overflow_y,
            p.clip_path,
            p.overflow_clip_margin,
            None,
        ),
        _ => {
            let Some(cs) = call_global(scope, global, "getComputedStyle", &[anc.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return (false, None, None);
            };
            if has_degenerate_3d_transform_from_cs(scope, cs) {
                return (true, None, None);
            }
            (
                pos_kind_from_str(&cs_str(scope, cs, "position")),
                cs_str(scope, cs, "overflowX"),
                cs_str(scope, cs, "overflowY"),
                cs_str(scope, cs, "clipPath"),
                cs_str(scope, cs, "overflowClipMargin"),
                Some(cs),
            )
        }
    };
    if let (Some(id), Some(pm)) = (anc_nid, pos_cache) {
        pm.insert(id, pos_kind);
    }
    let pos_fixed = pos_kind == 2;
    let ox_clips = !ox.is_empty() && ox != "visible";
    let oy_clips = !oy.is_empty() && oy != "visible";
    let is_scroll_container = matches!(ox.as_str(), "hidden" | "scroll" | "auto" | "overlay")
        || matches!(oy.as_str(), "hidden" | "scroll" | "auto" | "overlay");
    let cp_trimmed = cp_raw.trim();
    let has_clip_path = !cp_trimmed.is_empty() && !cp_trimmed.eq_ignore_ascii_case("none");

    if !ox_clips && !oy_clips && !has_clip_path {
        return (
            false,
            Some(ClipBox {
                pos_fixed,
                ox_clips: false,
                oy_clips: false,
                is_scroll_container: false,
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            }),
            None,
        );
    }

    let cached_bcr = anc_nid.and_then(|id| bcr_cache.as_deref().and_then(|m| m.get(&id).copied()));
    let (bx, by, bw, bh) = match cached_bcr {
        Some(r) => r,
        None => {
            let Some(bcr) = call_method(scope, anc, "getBoundingClientRect", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return (false, None, None);
            };
            let r = rect_nums(scope, bcr);
            if let (Some(id), Some(m)) = (anc_nid, bcr_cache) {
                m.insert(id, r);
            }
            r
        }
    };

    let cb = if ox_clips || oy_clips {
        let pad_box = if let Some(g) = query_client_offset_geom(scope, global, anc, false) {
            let z = query_node_css_zoom(scope, global, anc);
            (bx + g[1] * z, by + g[0] * z, g[2] * z, g[3] * z)
        } else {
            (bx, by, bw, bh)
        };
        let (x, y, w, h) = super::super::intersection_root::apply_overflow_clip_margin(
            scope, global, anc, cs_opt, bx, by, bw, bh, pad_box, &ox, &oy, &ocm_raw,
        );
        ClipBox {
            pos_fixed,
            ox_clips,
            oy_clips,
            is_scroll_container,
            x,
            y,
            w,
            h,
        }
    } else {
        ClipBox {
            pos_fixed,
            ox_clips,
            oy_clips,
            is_scroll_container,
            x: bx,
            y: by,
            w: bw,
            h: bh,
        }
    };
    let cp = if has_clip_path {
        super::super::intersection_proj::parse_clip_path_bbox_for_el(
            scope, anc, cp_trimmed, cb.x, cb.y, cb.w, cb.h,
        )
    } else {
        None
    };
    (false, Some(cb), cp)
}

fn has_display_none_chain_with_map(
    map: &mut FxMap<i32, bool>,
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let start_nid = nid_i32(scope, el);
    if let Some(id) = start_nid {
        if let Some(&cached) = map.get(&id) {
            return cached;
        }
        if !has_live_waapi_animations(scope, global)
            && !crate::document::has_active_css_animations(scope)
        {
            let ivp = super::super::domcore_elem_box::resolve_iframe_vp_cached(scope, global, el);
            if let Some(ans) = crate::layout_host::with_layout_host_ref(scope, |h| {
                h.has_display_none_chain_in(id, ivp)
            })
            .flatten()
            {
                map.insert(id, ans);
                return ans;
            }
        }
    }
    let mut visited = Vec::new();
    let mut cur = Some(el);
    let mut result = false;
    for _ in 0..4096 {
        let Some(node) = cur else {
            break;
        };
        if scope.is_execution_terminating() {
            return false;
        }
        if let Some(id) = nid_i32(scope, node) {
            if let Some(&cached) = map.get(&id) {
                result = cached;
                break;
            }
            visited.push(id);
        }
        if display_none_rust(scope, global, node) {
            result = true;
            break;
        }
        cur = flat_tree_parent(scope, node);
    }
    for id in visited {
        map.insert(id, result);
    }
    result
}

/// Per-sweep memoization shared across ALL live `IntersectionObserver`s until
/// any user JS callback fires (at which point `clear()` invalidates everything).
#[derive(Default)]
pub(crate) struct IoPassCache {
    viewport: Option<(f64, f64)>,
    display_none_chain: FxMap<i32, bool>,
    bcr_cache: FxMap<i32, Rect4>,
    target_styles: FxMap<i32, TargetStyleEval>,
    elem_pos_kind: FxMap<i32, u8>,
    body_propagates: FxMap<i32, bool>,
    iframe_vps: FxMap<i32, (f64, f64)>,
    frame_boxes: FxMap<i32, Rect4>,
    frame_cs: FxMap<i32, FrameCsCache>,
    same_origin_docs: FxMap<(i32, i32), bool>,
    ancestors: FxMap<i32, AncestorClipEval>,
    scroll_margins: Vec<String>,
    chain_clips: FxMap<(i32, u32, i32), Option<Rect4>>,
}

impl IoPassCache {
    pub(crate) fn viewport(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
    ) -> (f64, f64) {
        if let Some(vp) = self.viewport {
            return vp;
        }
        let vp = implicit_root_viewport(scope, global);
        self.viewport = Some(vp);
        vp
    }

    pub(crate) fn bcr(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        el: Local<'_, v8::Object>,
    ) -> (f64, f64, f64, f64) {
        let id_opt = nid_i32(scope, el);
        if let Some(r) = id_opt.and_then(|id| self.bcr_cache.get(&id).copied()) {
            return r;
        }
        let r = call_method(scope, el, "getBoundingClientRect", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|o| rect_nums(scope, o))
            .unwrap_or((0.0, 0.0, 0.0, 0.0));
        if let Some(id) = id_opt {
            self.bcr_cache.insert(id, r);
        }
        r
    }

    pub(crate) fn has_display_none_chain(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
        el: Local<'_, v8::Object>,
    ) -> bool {
        has_display_none_chain_with_map(&mut self.display_none_chain, scope, global, el)
    }

    pub(crate) fn eval_target_style(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
        to: Local<'_, v8::Object>,
    ) -> TargetStyleEval {
        let id_opt = nid_i32(scope, to);
        if let Some(cached) = id_opt.and_then(|id| self.target_styles.get(&id)) {
            return cached.clone();
        }
        let io_props = if !has_live_waapi_animations(scope, global)
            && !crate::document::has_active_css_animations(scope)
        {
            id_opt.and_then(|id| {
                crate::layout_host::with_layout_host(scope, |h| h.io_style_props(id)).flatten()
            })
        } else {
            None
        };
        let (eval, pos_kind) = match io_props {
            Some(p) if is_definitely_non_degenerate_transform(&p.transform) => {
                let pk = pos_kind_from_str(&p.position);
                let trimmed = p.clip_path.trim();
                let clip_path = (!trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("none"))
                    .then_some(p.clip_path);
                (
                    TargetStyleEval {
                        deg_3d: false,
                        pos_fixed: pk == 2,
                        clip_path,
                    },
                    pk,
                )
            }
            _ => match call_global(scope, global, "getComputedStyle", &[to.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                None => (
                    TargetStyleEval {
                        deg_3d: false,
                        pos_fixed: false,
                        clip_path: None,
                    },
                    0,
                ),
                Some(cs) => {
                    if has_degenerate_3d_transform_from_cs(scope, cs) {
                        (
                            TargetStyleEval {
                                deg_3d: true,
                                pos_fixed: false,
                                clip_path: None,
                            },
                            0,
                        )
                    } else {
                        let pk = pos_kind_from_str(&cs_str(scope, cs, "position"));
                        let cp = cs_str(scope, cs, "clipPath");
                        let trimmed = cp.trim();
                        let clip_path = (!trimmed.is_empty()
                            && !trimmed.eq_ignore_ascii_case("none"))
                        .then_some(cp);
                        (
                            TargetStyleEval {
                                deg_3d: false,
                                pos_fixed: pk == 2,
                                clip_path,
                            },
                            pk,
                        )
                    }
                }
            },
        };
        if let Some(id) = id_opt {
            self.elem_pos_kind.insert(id, pos_kind);
            self.target_styles.insert(id, eval.clone());
        }
        eval
    }

    pub(crate) fn containing_block_parent<'s>(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        global: Local<'_, v8::Object>,
        el: Local<'_, v8::Object>,
    ) -> Option<Local<'s, v8::Object>> {
        let id_opt = nid_i32(scope, el);
        let pk = if let Some(cached) = id_opt.and_then(|id| self.elem_pos_kind.get(&id).copied()) {
            cached
        } else {
            let io_pos = if !has_live_waapi_animations(scope, global)
                && !crate::document::has_active_css_animations(scope)
            {
                id_opt
                    .and_then(|id| {
                        crate::layout_host::with_layout_host(scope, |h| h.io_style_props(id))
                            .flatten()
                    })
                    .map(|p| p.position)
            } else {
                None
            };
            let pos = io_pos.unwrap_or_else(|| {
                call_global(scope, global, "getComputedStyle", &[el.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .map(|cs| cs_str(scope, cs, "position"))
                    .unwrap_or_default()
            });
            let k = pos_kind_from_str(&pos);
            if let Some(id) = id_opt {
                self.elem_pos_kind.insert(id, k);
            }
            k
        };
        if pk == 0 {
            return flat_tree_parent(scope, el);
        }
        super::super::intersection_root::containing_block_parent_positioned(
            scope,
            global,
            el,
            pk == 1,
        )
    }

    pub(crate) fn body_propagates_overflow(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
        el: Local<'_, v8::Object>,
    ) -> bool {
        let id_opt = nid_i32(scope, el);
        if let Some(hit) = id_opt.and_then(|id| self.body_propagates.get(&id).copied()) {
            return hit;
        }
        let val = super::super::intersection_root::body_propagates_overflow_to_viewport(
            scope, global, el,
        );
        if let Some(id) = id_opt {
            self.body_propagates.insert(id, val);
        }
        val
    }

    pub(crate) fn same_origin_domain(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
        doc_a: Local<'_, v8::Object>,
        doc_b: Local<'_, v8::Object>,
    ) -> bool {
        if doc_a.strict_equals(doc_b.into()) {
            return true;
        }
        let key_opt = doc_cache_key(scope, doc_a).zip(doc_cache_key(scope, doc_b));
        if let Some(hit) = key_opt.and_then(|k| self.same_origin_docs.get(&k).copied()) {
            return hit;
        }
        let res =
            super::super::intersection_root::is_same_origin_domain(scope, global, doc_a, doc_b);
        if let Some((ka, kb)) = key_opt {
            self.same_origin_docs.insert((ka, kb), res);
            self.same_origin_docs.insert((kb, ka), res);
        }
        res
    }

    pub(crate) fn iframe_viewport_wh_cached(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
        doc: Local<'_, v8::Object>,
        el_in_doc: Local<'_, v8::Object>,
    ) -> (f64, f64) {
        let key = doc_cache_key(scope, doc);
        if let Some(hit) = key.and_then(|k| self.iframe_vps.get(&k).copied()) {
            return hit;
        }
        let vp = super::super::intersection_proj::iframe_viewport_wh_uncached(
            scope, global, doc, el_in_doc,
        );
        if let Some(k) = key {
            self.iframe_vps.insert(k, vp);
        }
        vp
    }

    pub(crate) fn frame_vp_box(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
        frame_el: Local<'_, v8::Object>,
    ) -> Rect4 {
        let id_opt = nid_i32(scope, frame_el);
        if let Some(hit) = id_opt.and_then(|id| self.frame_boxes.get(&id).copied()) {
            return hit;
        }
        let r =
            super::super::intersection_proj::untransformed_frame_vp_box(scope, global, frame_el);
        if let Some(id) = id_opt {
            self.frame_boxes.insert(id, r);
        }
        r
    }

    pub(crate) fn frame_cs_cached(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
        frame_el: Local<'_, v8::Object>,
        frame_rect: Rect4,
    ) -> FrameCsCache {
        let id_opt = nid_i32(scope, frame_el);
        if let Some(hit) = id_opt.and_then(|id| self.frame_cs.get(&id).copied()) {
            return hit;
        }
        let info = super::super::intersection_proj::eval_frame_cs_uncached(
            scope, global, frame_el, frame_rect,
        );
        if let Some(id) = id_opt {
            self.frame_cs.insert(id, info);
        }
        info
    }

    pub(crate) fn eval_ancestor_clip(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
        anc: Local<'_, v8::Object>,
    ) -> AncestorClipEval {
        let anc_nid = nid_i32(scope, anc);
        if let Some(cached) = anc_nid.and_then(|id| self.ancestors.get(&id).copied()) {
            return cached;
        }
        let entry = eval_ancestor_clip_uncached(
            scope,
            global,
            anc,
            Some(&mut self.bcr_cache),
            Some(&mut self.elem_pos_kind),
        );
        if let Some(id) = anc_nid {
            self.ancestors.insert(id, entry);
        }
        entry
    }

    fn intern_scroll_margin(&mut self, sm: &str) -> u32 {
        if let Some(pos) = self.scroll_margins.iter().position(|s| s == sm) {
            return pos as u32;
        }
        let id = self.scroll_margins.len() as u32;
        self.scroll_margins.push(sm.to_string());
        id
    }

    /// Evaluate and memoize the cumulative ancestor clip box from `start_anc`
    /// up to `root_el` (or viewport root / fixed barrier). Returns `None` if a
    /// degenerate 3D transform occurs along the chain.
    pub(crate) fn eval_ancestor_chain_clip(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
        start_anc: Local<'_, v8::Object>,
        root_el: Option<Local<'_, v8::Object>>,
        scroll_margin: &str,
    ) -> Option<(f64, f64, f64, f64)> {
        let sm_id = self.intern_scroll_margin(scroll_margin);
        let root_key = match root_el {
            None => Some(i32::MIN),
            Some(r) => nid_i32(scope, r),
        };
        let has_nonzero_sm = !scroll_margin.is_empty() && scroll_margin != "0px 0px 0px 0px";
        let mut steps: Vec<(Option<i32>, Rect4)> = Vec::new();
        let mut base: Option<Rect4> = Some((
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::INFINITY,
        ));
        let mut cur = Some(start_anc);
        let mut terminated = false;
        for _ in 0..4096 {
            let Some(anc) = cur else {
                break;
            };
            if root_el.is_some_and(|r| anc.strict_equals(r.into()))
                || (root_el.is_none() && is_viewport_root(scope, anc))
            {
                break;
            }
            if scope.is_execution_terminating() {
                terminated = true;
                break;
            }
            let anc_nid = nid_i32(scope, anc);
            if let (Some(rk), Some(aid)) = (root_key, anc_nid)
                && let Some(&cached) = self.chain_clips.get(&(rk, sm_id, aid))
            {
                base = cached;
                break;
            }
            if self.body_propagates_overflow(scope, global, anc) {
                cur = self.containing_block_parent(scope, global, anc);
                continue;
            }
            let (deg_3d, cb_opt, cp_bbox) = self.eval_ancestor_clip(scope, global, anc);
            if deg_3d {
                base = None;
                if let (Some(rk), Some(aid)) = (root_key, anc_nid) {
                    self.chain_clips.insert((rk, sm_id, aid), None);
                }
                break;
            }
            let mut local_box = (
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
                f64::INFINITY,
                f64::INFINITY,
            );
            let mut stop_fixed = false;
            if let Some(cb) = cb_opt {
                local_box = compute_ancestor_clip_box(&cb, cp_bbox, scroll_margin, has_nonzero_sm);
                if cb.pos_fixed && root_el.is_none() {
                    stop_fixed = true;
                }
            }
            steps.push((anc_nid, local_box));
            if stop_fixed {
                break;
            }
            cur = self.containing_block_parent(scope, global, anc);
        }
        let mut acc = base;
        for (anc_nid_opt, (cx0, cy0, cx1, cy1)) in steps.into_iter().rev() {
            if let Some((ax0, ay0, ax1, ay1)) = acc {
                acc = Some((ax0.max(cx0), ay0.max(cy0), ax1.min(cx1), ay1.min(cy1)));
            }
            if !terminated && let (Some(rk), Some(aid)) = (root_key, anc_nid_opt) {
                self.chain_clips.insert((rk, sm_id, aid), acc);
            }
        }
        acc
    }
}

// ---------------------------------------------------------------------------
// 4. Shared ResizeObserver pass cache
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct RoMetrics {
    pub pad_l: f64,
    pub pad_t: f64,
    pub cw: f64,
    pub ch: f64,
    pub c_inl: f64,
    pub c_blk: f64,
    pub b_inl: f64,
    pub b_blk: f64,
    pub dp_inl: f64,
    pub dp_blk: f64,
}

#[derive(Default)]
pub(crate) struct RoPassCache {
    dpr: Option<f64>,
    display_none_chain: FxMap<i32, bool>,
    pub(crate) metrics: FxMap<i32, RoMetrics>,
}

impl RoPassCache {
    pub(crate) fn clear(&mut self) {
        self.dpr = None;
        self.display_none_chain.clear();
        self.metrics.clear();
    }

    pub(crate) fn dpr(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
    ) -> f64 {
        if let Some(v) = self.dpr {
            return v;
        }
        let dpr_k = istr(scope, b"devicePixelRatio");
        let v = global
            .get(scope, dpr_k.into())
            .and_then(|n| n.number_value(scope))
            .filter(|n| n.is_finite() && *n > 0.0)
            .unwrap_or(1.0);
        self.dpr = Some(v);
        v
    }

    pub(crate) fn has_display_none_chain(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
        el: Local<'_, v8::Object>,
    ) -> bool {
        has_display_none_chain_with_map(&mut self.display_none_chain, scope, global, el)
    }
}

// ---------------------------------------------------------------------------
// 5. IntersectionObserver v2 SVG & box-reflect helpers (moved from intersection_api.rs)
// ---------------------------------------------------------------------------

fn svg_attr_len(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    name: &str,
    basis: f64,
) -> Option<f64> {
    let k = v8::String::new(scope, name).unwrap();
    let s = call_method(scope, el, "getAttribute", &[k.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))?;
    let t = s.trim();
    if let Some(p) = t.strip_suffix('%') {
        p.trim().parse::<f64>().ok().map(|v| basis * v / 100.0)
    } else {
        t.strip_suffix("px").unwrap_or(t).trim().parse::<f64>().ok()
    }
}

pub(crate) fn svg_elem_vp_rect(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    tag: &str,
) -> Option<(f64, f64, f64, f64)> {
    let mut anc = Vec::new();
    let mut cur = flat_tree_parent(scope, el);
    let mut root_box = None;
    for _ in 0..32 {
        let Some(p) = cur else { break };
        let pt = get_prop(scope, p, "localName")
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        if pt == "svg" {
            if let Some(ro) = call_method(scope, p, "getBoundingClientRect", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let (sx, sy, sw, sh) = rect_nums(scope, ro);
                if sw > 0.0 || sh > 0.0 {
                    root_box = Some((sx, sy, sw, sh));
                    break;
                }
            }
            anc.push(p);
        }
        cur = flat_tree_parent(scope, p);
    }
    let (mut bx, mut by, mut bw, mut bh) = root_box?;
    for p in anc.into_iter().rev() {
        bx += svg_attr_len(scope, p, "x", bw).unwrap_or(0.0);
        by += svg_attr_len(scope, p, "y", bh).unwrap_or(0.0);
        bw = svg_attr_len(scope, p, "width", bw).unwrap_or(bw);
        bh = svg_attr_len(scope, p, "height", bh).unwrap_or(bh);
    }
    if tag == "circle" {
        let cx = svg_attr_len(scope, el, "cx", bw).unwrap_or(0.0);
        let cy = svg_attr_len(scope, el, "cy", bh).unwrap_or(0.0);
        let r = svg_attr_len(scope, el, "r", bw).unwrap_or(0.0);
        return (r > 0.0).then_some((bx + cx - r, by + cy - r, 2.0 * r, 2.0 * r));
    }
    let x = svg_attr_len(scope, el, "x", bw).unwrap_or(0.0);
    let y = svg_attr_len(scope, el, "y", bh).unwrap_or(0.0);
    let w = svg_attr_len(scope, el, "width", bw).unwrap_or(0.0);
    let h = svg_attr_len(scope, el, "height", bh).unwrap_or(0.0);
    if w > 0.0 || h > 0.0 {
        return Some((bx + x, by + y, w.max(1.0), h.max(1.0)));
    }
    if matches!(tag, "g" | "text" | "tspan" | "path" | "polygon" | "svg") {
        let qk = v8::String::new(
            scope,
            "rect,image,foreignObject,circle,ellipse,polygon,path",
        )
        .unwrap();
        let first_w = call_method(scope, el, "querySelector", &[qk.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|ch| {
                let cw = svg_attr_len(scope, ch, "width", bw).unwrap_or(0.0);
                let chh = svg_attr_len(scope, ch, "height", bh).unwrap_or(0.0);
                let cx = svg_attr_len(scope, ch, "x", bw).unwrap_or(0.0);
                let cy = svg_attr_len(scope, ch, "y", bh).unwrap_or(0.0);
                (cw > 0.0 || chh > 0.0).then_some((bx + cx, by + cy, cw.max(1.0), chh.max(1.0)))
            });
        return Some(first_w.unwrap_or((bx + x, by + y, bw.clamp(1.0, 10.0), bh.clamp(1.0, 10.0))));
    }
    None
}

pub(crate) fn box_reflect_rect(
    raw: &str,
    base: (f64, f64, f64, f64),
) -> Option<(f64, f64, f64, f64)> {
    let mut parts = raw.split_whitespace();
    let dir = parts.next()?.to_ascii_lowercase();
    let off = parts
        .next()
        .and_then(|t| crate::webidl::dom::intersection_proj::parse_len_pct(t, 0.0))
        .unwrap_or(0.0);
    let w = base.2 - base.0;
    let h = base.3 - base.1;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    match dir.as_str() {
        "below" => Some((base.0, base.3 + off, base.2, base.3 + off + h)),
        "above" => Some((base.0, base.1 - off - h, base.2, base.1 - off)),
        "right" => Some((base.2 + off, base.1, base.2 + off + w, base.3)),
        "left" => Some((base.0 - off - w, base.1, base.0 - off, base.3)),
        _ => None,
    }
}

pub(crate) fn matched_box_reflect(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    cs: Local<'_, v8::Object>,
) -> String {
    let v = cs_str(scope, cs, "-webkit-box-reflect");
    if !v.is_empty() && v != "none" {
        return v;
    }
    if let Some(st) =
        get_prop(scope, el, "style").and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let pk = v8::String::new(scope, "-webkit-box-reflect").unwrap();
        if let Some(sv) = call_method(scope, st, "getPropertyValue", &[pk.into()])
            .filter(|x| x.is_string())
            .map(|x| x.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty() && s != "none")
        {
            return sv;
        }
    }
    let Some(sheets) =
        get_prop(scope, doc, "styleSheets").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return String::new();
    };
    let slen = get_prop(scope, sheets, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(32);
    let pk = v8::String::new(scope, "-webkit-box-reflect").unwrap();
    for si in 0..slen {
        let Some(sh) = sheets
            .get_index(scope, si)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(rules) =
            get_prop(scope, sh, "cssRules").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let rlen = get_prop(scope, rules, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(128);
        for ri in 0..rlen {
            let Some(rule) = rules
                .get_index(scope, ri)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let Some(rst) =
                get_prop(scope, rule, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let rv = call_method(scope, rst, "getPropertyValue", &[pk.into()])
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if rv.is_empty() || rv == "none" {
                continue;
            }
            if let Some(sel) = get_prop(scope, rule, "selectorText").filter(|v| v.is_string()) {
                v8::tc_scope!(let tc, scope);
                if call_method(tc, el, "matches", &[sel]).is_some_and(|v| v.boolean_value(tc)) {
                    return rv;
                }
            }
        }
    }
    String::new()
}
