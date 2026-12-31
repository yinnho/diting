//! Direct `LayoutStyleHost` single-property fast path and full-snapshot refresh helpers
//! for `computed_style_d1q.rs`.

use std::fmt::Write as _;

use crate::webidl::core::v8_util::set_prop_bool;
use v8::Local;

use super::{
    cs_elem_snapshot_definitely_empty, mark_cs_elem_snapshot_populated, rendered_own_prop,
};
use crate::webidl::core::bootstrap::current_mutation_epoch;
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};

pub(super) enum FastPropOutcome {
    Hit(String),
    SnapshotFreshMiss,
    NeedsRefresh,
}

fn build_prop_arg2(prop: &str, arg2_base: &str, style_only: bool) -> String {
    let mut out = String::with_capacity(prop.len() + arg2_base.len() + 12);
    out.push_str(prop);
    if !arg2_base.is_empty() {
        if !arg2_base.starts_with('|') {
            out.push('|');
        }
        out.push_str(arg2_base);
    }
    if style_only {
        out.push_str("|style_only");
    }
    out
}

/// Format `<prop>[|<pseudo>][|vp=<w>,<h>[,noscroll]][|style_only]` directly into
/// a stack `[u8; 128]` buffer when it fits (zero heap allocation on hot paths).
struct StackArg2 {
    buf: [u8; 128],
    len: usize,
    overflow: Option<String>,
}

impl StackArg2 {
    #[inline]
    fn new(
        prop: &str,
        pseudo: Option<&str>,
        vp: Option<(f32, f32, bool)>,
        style_only: bool,
    ) -> Self {
        let mut s = Self {
            buf: [0u8; 128],
            len: 0,
            overflow: None,
        };
        let ok = s.push(prop)
            && match pseudo {
                Some(p) => s.push("|") && s.push(p),
                None => true,
            }
            && match vp {
                Some((w, h, no_scroll)) => s.push_vp(w, h, no_scroll),
                None => true,
            }
            && (!style_only || s.push("|style_only"));
        if !ok {
            let mut arg2_base = String::new();
            if let Some(p) = pseudo {
                arg2_base.push_str(p);
            }
            if let Some((w, h, no_scroll)) = vp {
                arg2_base.push_str("|vp=");
                arg2_base.push_str(&crate::webidl::dom::domcore_elem_box::format_iframe_vp_arg(
                    w, h, no_scroll,
                ));
            }
            s.overflow = Some(build_prop_arg2(prop, &arg2_base, style_only));
        }
        s
    }

    #[inline(always)]
    fn push(&mut self, part: &str) -> bool {
        let b = part.as_bytes();
        if self.len + b.len() > self.buf.len() {
            return false;
        }
        self.buf[self.len..self.len + b.len()].copy_from_slice(b);
        self.len += b.len();
        true
    }

    #[inline]
    fn push_vp(&mut self, w: f32, h: f32, no_scroll: bool) -> bool {
        struct SliceWriter<'a> {
            buf: &'a mut [u8],
            pos: usize,
        }
        impl std::fmt::Write for SliceWriter<'_> {
            fn write_str(&mut self, s: &str) -> std::fmt::Result {
                let b = s.as_bytes();
                if self.pos + b.len() > self.buf.len() {
                    return Err(std::fmt::Error);
                }
                self.buf[self.pos..self.pos + b.len()].copy_from_slice(b);
                self.pos += b.len();
                Ok(())
            }
        }
        let mut wr = SliceWriter {
            buf: &mut self.buf,
            pos: self.len,
        };
        let res = if no_scroll {
            write!(wr, "|vp={w},{h},noscroll")
        } else {
            write!(wr, "|vp={w},{h}")
        };
        if res.is_ok() {
            self.len = wr.pos;
            true
        } else {
            false
        }
    }

    #[inline(always)]
    fn as_str(&self) -> &str {
        match &self.overflow {
            Some(s) => s.as_str(),
            None => unsafe { std::str::from_utf8_unchecked(&self.buf[..self.len]) },
        }
    }
}

type ElemNidAndVp = (u32, Option<(f32, f32, bool)>);

/// Fast pure-Rust `(nid, iframe_vp)` lookup using the host's epoch-validated
/// `cached_iframe_viewport` cache before falling back to JS `_ditingIframeViewport`.
#[inline]
fn el_nid_and_vp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
) -> Option<ElemNidAndVp> {
    let el_o = Local::<v8::Object>::try_from(el)
        .ok()
        .filter(|_| !el.is_null_or_undefined())?;
    let nid_i = crate::dom_wrapper::dom_node_nid(scope, el_o)?;
    if nid_i < 0 {
        return None;
    }
    let vp = if crate::dom_wrapper::has_child_iframes(scope) {
        crate::webidl::dom::domcore_elem_box::resolve_iframe_vp_cached(scope, global, el_o)
    } else {
        None
    };
    Some((nid_i as u32, vp))
}

pub(super) fn el_nid_and_arg2(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
) -> Option<(u32, String)> {
    let (nid, vp) = el_nid_and_vp(scope, global, el)?;
    let arg2 = match (pseudo_name, vp) {
        (Some(p), Some((w, h, ns))) => format!(
            "{p}|vp={}",
            crate::webidl::dom::domcore_elem_box::format_iframe_vp_arg(w, h, ns)
        ),
        (None, Some((w, h, ns))) => format!(
            "|vp={}",
            crate::webidl::dom::domcore_elem_box::format_iframe_vp_arg(w, h, ns)
        ),
        (Some(p), None) => p.to_string(),
        (None, None) => String::new(),
    };
    Some((nid, arg2))
}

pub(crate) fn current_snapshot_epoch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> f64 {
    current_mutation_epoch(scope, global)
        + crate::webidl::anim::anim_custom_sync::current_anim_override_epoch(scope, global)
}

pub(super) fn try_fast_prop_lookup(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_ref: Option<&str>,
    snapshot: Local<'_, v8::Object>,
    kebab: &str,
    need_layout: bool,
) -> FastPropOutcome {
    // Fast path for unpopulated element snapshots: skip `current_snapshot_epoch`
    // and V8 `snapshot.epoch` / `snapshot.hasLayout` lookups completely and go
    // straight to the single-property Rust cascade lookup.
    let direct_ok = !kebab.is_empty()
        && !kebab.starts_with("--")
        && !kebab.starts_with('_')
        && kebab.bytes().all(|b| b.is_ascii_lowercase() || b == b'-');
    if direct_ok
        && pseudo_ref.is_none()
        && let Some((nid, vp)) = el_nid_and_vp(scope, global, el)
        && cs_elem_snapshot_definitely_empty(scope, nid)
    {
        let prop_arg2 = StackArg2::new(kebab, None, vp, !need_layout);
        if let Some(val) = crate::layout_host::with_layout_host_ref(scope, |h| {
            h.computed_style_prop(nid as i32, prop_arg2.as_str())
        }) && !val.is_empty()
        {
            return FastPropOutcome::Hit(val);
        }
        return FastPropOutcome::NeedsRefresh;
    }
    let now = current_snapshot_epoch(scope, global);
    let cur_ep = get_prop(scope, snapshot, "epoch")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    if cur_ep == now {
        let has_layout =
            get_prop(scope, snapshot, "hasLayout").is_some_and(|v| v.boolean_value(scope));
        if !need_layout || has_layout {
            return match rendered_own_prop(scope, snapshot, kebab) {
                Some(hit) => FastPropOutcome::Hit(hit),
                None => FastPropOutcome::SnapshotFreshMiss,
            };
        }
    }
    if direct_ok && let Some((nid, vp)) = el_nid_and_vp(scope, global, el) {
        let prop_arg2 = StackArg2::new(kebab, pseudo_ref, vp, !need_layout);
        if let Some(val) = crate::layout_host::with_layout_host_ref(scope, |h| {
            h.computed_style_prop(nid as i32, prop_arg2.as_str())
        }) && !val.is_empty()
        {
            if cur_ep != now && cur_ep >= 0.0 {
                let nul = v8::null(scope);
                let neg1 = v8::Number::new(scope, -1.0);
                let f = v8::Boolean::new(scope, false);
                set_prop(scope, snapshot, "epoch", neg1.into());
                set_prop(scope, snapshot, "rendered", nul.into());
                set_prop(scope, snapshot, "customAll", f.into());
                set_prop(scope, snapshot, "customKeys", nul.into());
                set_prop(scope, snapshot, "hasLayout", f.into());
            }
            return FastPropOutcome::Hit(val);
        }
    }
    FastPropOutcome::NeedsRefresh
}

pub(super) fn call_custom_op(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
    op_name: &str,
    extra: Option<&str>,
) -> Option<String> {
    let (nid, arg2) = el_nid_and_arg2(scope, global, el, pseudo_name)?;
    if op_name == "op_dom_custom_prop" {
        let p = extra?;
        if p.starts_with("--") && !p.contains('|') && p.trim() == p {
            let prop_arg2 = build_prop_arg2(p, &arg2, true);
            if let Some(val) = crate::layout_host::with_layout_host(scope, |h| {
                h.computed_style_prop(nid as i32, &prop_arg2)
            }) {
                return Some(val);
            }
        }
        return crate::layout_host::with_layout_host(scope, |h| {
            h.dom_custom_prop_for(nid as i32, &arg2, p)
        });
    }
    None
}

fn hydrate_all_custom_props(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
    snapshot: Local<'_, v8::Object>,
) {
    if get_prop(scope, snapshot, "customAll").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let Some(rend) = get_prop(scope, snapshot, "rendered")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    set_prop_bool(scope, snapshot, "customAll", true);
    let Some((nid, arg2)) = el_nid_and_arg2(scope, global, el, pseudo_name) else {
        return;
    };
    let Some(entries) = crate::layout_host::with_layout_host(scope, |h| {
        h.dom_custom_props_all_for(nid as i32, &arg2)
    }) else {
        return;
    };
    if entries.is_empty() {
        return;
    }
    v8::tc_scope!(let tc, scope);
    for (k, v) in entries {
        if !tc.can_continue() {
            break;
        }
        let ks = v8_str(tc, &k);
        let vs = v8_str(tc, &v);
        let _ = rend.set(tc, ks.into(), vs.into());
    }
    if tc.has_caught() && tc.can_continue() {
        tc.reset();
    }
}

pub(crate) fn refresh_rendered_for_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) {
    let el = ctx
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let pseudo_opt = ctx
        .get_index(scope, 2)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    if let Some(snapshot) = ctx
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        refresh_rendered(scope, global, el, pseudo_opt.as_deref(), snapshot, false);
        hydrate_all_custom_props(scope, global, el, pseudo_opt.as_deref(), snapshot);
    }
}

pub(super) fn refresh_rendered(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
    snapshot: Local<'_, v8::Object>,
    need_layout: bool,
) {
    let now = current_snapshot_epoch(scope, global);
    let cur_ep = get_prop(scope, snapshot, "epoch")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    let has_layout = get_prop(scope, snapshot, "hasLayout").is_some_and(|v| v.boolean_value(scope));
    if cur_ep == now && (!need_layout || has_layout) {
        return;
    }
    let nv = v8::Number::new(scope, now);
    let nul = v8::null(scope);
    let f = v8::Boolean::new(scope, false);
    let hl = v8::Boolean::new(scope, need_layout);
    set_prop(scope, snapshot, "epoch", nv.into());
    set_prop(scope, snapshot, "rendered", nul.into());
    set_prop(scope, snapshot, "customAll", f.into());
    set_prop(scope, snapshot, "customKeys", nul.into());
    set_prop(scope, snapshot, "hasLayout", hl.into());

    let Some((nid, mut arg2_str)) = el_nid_and_arg2(scope, global, el, pseudo_name) else {
        return;
    };
    if pseudo_name.is_none() {
        mark_cs_elem_snapshot_populated(scope, nid);
    }
    if !need_layout {
        arg2_str.push_str("|style_only");
    }
    if let Some(Some(entries)) = crate::layout_host::with_layout_host(scope, |h| {
        h.computed_style_entries(nid as i32, &arg2_str)
    }) {
        v8::tc_scope!(let tc, scope);
        let obj = v8::Object::new(tc);
        for (k, v) in entries {
            let ks = v8_str(tc, &k);
            let vs = v8_str(tc, &v);
            let _ = obj.set(tc, ks.into(), vs.into());
        }
        set_prop(tc, snapshot, "rendered", obj.into());
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

pub(super) fn perspective_origin_local_wh(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    nid: i32,
) -> Option<(f64, f64)> {
    let g =
        crate::layout_host::with_layout_host_ref(scope, |h| h.local_geom(nid, None)).flatten()?;
    let (w, h) = (g[2], g[3]);
    (w.is_finite() && h.is_finite()).then_some((w, h))
}
