//! `v8::Proxy`-backed `CSSStyleDeclaration` surface and
//! `Window.getComputedStyle` entry point.
//!
//! Split out of `computed_style_d1q.rs` so the computed-property lookup table
//! and the Proxy/WebIDL interface each stay concise and well below the
//! 1,500-line god-file cap.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, as_set, idx_fn, idx_obj, priv_get, priv_get_obj, priv_set, prop_obj,
    prop_u32, webidl_cb,
};
use v8::{Local, Name};

use super::computed_style::{
    cs_val_v8_str, get_snapshot_obj, is_empty_computed_style, lookup_prop, lookup_prop_preparsed,
    normalize_pseudo_elt, prop_to_kebab_cow, refresh_rendered_for_ctx, try_lookup_prop_v8_fast,
    v8_val_ascii_cow,
};
use super::computed_style_norm::{cb_cs_px_set, cb_cs_readonly_throw, parse_canonical_uint};
use super::computed_style_tables::COMPUTED_PROPS_KEBAB;
use crate::webidl::crypto::crypto_keys::{set_bool, set_str};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{RawCb, make_native_fn};

const PRIV_CS_CTX: &[u8] = b"diting#cs_ctx";
const PRIV_CS_SHARED_HANDLER: &[u8] = b"diting#cs_shared_handler";
const PRIV_CS_DEFAULT_PROTO: &[u8] = b"diting#cs_default_proto";

/// Extract the computed-style `ctx` array from either the Proxy target's
/// `PRIV_CS_CTX` private slot (shared stateless handler path) or `args.data()`.
#[inline]
fn ctx_from_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'_, v8::Object>,
    data: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    priv_get(scope, target, PRIV_CS_CTX)
        .and_then(as_arr)
        .or_else(|| as_arr(data))
}

/// Lazily materialize `ctx[1]` (the element's inline `CSSStyleDeclaration`
/// target) only when an inline fallback or disconnected-element path needs it,
/// avoiding 1,500+ eager `el.style` proxy creations during `getComputedStyle`.
pub(crate) fn ensure_cs_style_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) -> Local<'s, v8::Object> {
    if let Some(existing) = idx_obj(scope, ctx, 1) {
        return existing;
    }
    let el = ctx
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let style = as_obj(el)
        .and_then(|eo| {
            get_prop(scope, eo, "style")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| get_prop(scope, eo, "_style").filter(|v| v.boolean_value(scope)))
        })
        .and_then(as_obj)
        .or_else(|| super::css_decl::create_decl_raw(scope, global, None))
        .unwrap_or_else(|| v8::Object::new(scope));
    ctx.set_index(scope, 1, style.into());
    style
}

/// Shared stateless Proxy handler per realm (6 V8 functions allocated ONCE per
/// page instead of 6 fresh closures on every `getComputedStyle(el)` call).
fn shared_cs_handler<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(h) = priv_get_obj(scope, global, PRIV_CS_SHARED_HANDLER) {
        return h;
    }
    let handler = v8::Object::new(scope);
    for (tname, tcb) in [
        ("get", cb_cs_px_get as RawCb),
        ("set", cb_cs_px_set as RawCb),
        ("ownKeys", cb_cs_px_own_keys as RawCb),
        ("getOwnPropertyDescriptor", cb_cs_px_gopd as RawCb),
        ("has", cb_cs_px_has as RawCb),
        ("getPrototypeOf", cb_cs_px_get_proto as RawCb),
    ] {
        if let Some(tf) = v8::Function::builder_raw(tcb)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            set_prop(scope, handler, tname, tf.into());
        }
    }
    priv_set(scope, global, PRIV_CS_SHARED_HANDLER, handler.into());
    handler
}

/// Cached `v8::Array` of custom property names (`--*`) stored on
/// `snapshot.customKeys` for the active mutation epoch. Keeps indexed
/// `CSSStyleDeclaration` access (`G[i]`, `G.item(i)`, `getOwnPropertyDescriptor`,
/// `i in G`, `G.length`) O(1) instead of rescanning `rendered` on every index
/// (O(N²) in `for (var k in getComputedStyle(document.documentElement))` on
/// design-system pages with 1,500+ `:root` CSS variables).
fn custom_props_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Array>> {
    if is_empty_computed_style(scope, ctx) {
        return None;
    }
    if let Some(snapshot) = idx_obj(scope, ctx, 3) {
        let now = super::computed_style::current_snapshot_epoch(scope, global);
        let cur_ep = get_prop(scope, snapshot, "epoch")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(-1.0);
        if cur_ep == now
            && let Some(cached) = get_prop(scope, snapshot, "customKeys").and_then(as_arr)
        {
            return Some(cached);
        }
    }
    refresh_rendered_for_ctx(scope, global, ctx);
    let snapshot_opt = idx_obj(scope, ctx, 3);
    let rend_opt = snapshot_opt
        .and_then(|s| get_prop(scope, s, "rendered"))
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj);
    if let Some(rend) = rend_opt {
        let arr = v8::Array::new(scope, 0);
        let mut out_idx: u32 = 0;
        if let Some(names) = rend.get_own_property_names(scope, Default::default()) {
            for i in 0..names.length() {
                if let Some(k) = names.get_index(scope, i)
                    && k.is_string()
                    && k.to_rust_string_lossy(scope).starts_with("--")
                {
                    arr.set_index(scope, out_idx, k);
                    out_idx += 1;
                }
            }
        }
        if let Some(snapshot) = snapshot_opt {
            set_prop(scope, snapshot, "customKeys", arr.into());
        }
        // Snapshot is authoritative for connected elements; do not re-expose
        // guaranteed-invalid inline custom properties.
        return Some(arr);
    }
    let pseudo_is_none = ctx.get_index(scope, 2).is_none_or(|v| !v.is_string());
    if !pseudo_is_none {
        return None;
    }
    let target = ensure_cs_style_target(scope, global, ctx);
    const MAX_STYLE_CUSTOM_SCAN: u32 = 16_384;
    let arr = v8::Array::new(scope, 0);
    let mut out_idx: u32 = 0;
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    v8::tc_scope!(let tc, scope);
    let len = prop_u32(tc, target, "length")
        .unwrap_or(0)
        .min(MAX_STYLE_CUSTOM_SCAN);
    for i in 0..len {
        if tc.has_caught() || !tc.can_continue() {
            break;
        }
        let iv = v8::Integer::new_from_unsigned(tc, i);
        if let Some(pv) =
            call_method(tc, target, "item", &[iv.into()]).or_else(|| target.get_index(tc, i))
            && pv.is_string()
        {
            let s = pv.to_rust_string_lossy(tc);
            if s.starts_with("--") && seen.insert(s) {
                arr.set_index(tc, out_idx, pv);
                out_idx += 1;
            }
        }
    }
    if tc.has_caught() && tc.can_continue() {
        tc.reset();
    }
    Some(arr)
}

fn custom_props_len(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) -> u32 {
    custom_props_array(scope, global, ctx)
        .map(|a| a.length())
        .unwrap_or(0)
}

pub(crate) fn custom_prop_at<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    rel_idx: usize,
) -> Option<Local<'s, v8::Value>> {
    let idx_u32 = u32::try_from(rel_idx).ok()?;
    let arr = custom_props_array(scope, global, ctx)?;
    if idx_u32 >= arr.length() {
        return None;
    }
    arr.get_index(scope, idx_u32)
}

webidl_cb!(pub(crate) fn cb_cs_item_checked(scope, args, mut rv) {
    let is_empty = match Local::<v8::Array>::try_from(args.data()) {
        Ok(ctx) => is_empty_computed_style(scope, ctx),
        Err(_) => true,
    };
    if is_empty {
        rv.set(v8_str(scope, "").into());
    } else {
        super::computed_style_norm::cs_item_impl(scope, &args, &mut rv);
    }
});

webidl_cb!(pub(crate) fn cb_cs_get_prop_val(scope, args, mut rv) -> Option<()> {
    super::computed_style::cs_lookup_impl(scope, &args, &mut rv)?;
});

fn css_names_has(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    prop: Local<'_, v8::Value>,
) -> bool {
    priv_get_obj(scope, global, b"diting#g:cssNames")
        .and_then(|cn| get_prop(scope, cn, "set"))
        .and_then(as_set)
        .and_then(|s| s.has(scope, prop))
        .unwrap_or(false)
}

webidl_cb!(pub(crate) fn cb_cs_px_get(scope, args, mut rv) {
    let Some(px_target) = as_obj(args.get(0)) else {
        return;
    };
    let Some(ctx) = ctx_from_target(scope, px_target, args.data()) else {
        return;
    };
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);

    if prop.is_symbol() {
        if prop.strict_equals(v8::Symbol::get_to_primitive(scope).into()) {
            rv.set_undefined();
            return;
        }
        if prop.strict_equals(v8::Symbol::get_to_string_tag(scope).into()) {
            rv.set(v8_str(scope, "CSSStyleDeclaration").into());
            return;
        }
        let target = ensure_cs_style_target(scope, global, ctx);
        if target.has(scope, prop).unwrap_or(false) {
            rv_opt(&mut rv, target.get(scope, prop));
        }
        return;
    }

    let mut raw_buf = [0u8; 96];
    let s = v8_val_ascii_cow(scope, prop, &mut raw_buf);
    match s.as_ref() {
        "constructor" => {
            rv_opt(&mut rv, get_prop(scope, global, "CSSStyleDeclaration"));
            return;
        }
        "getPropertyValue" => {
            if let Some(f) = idx_fn(scope, ctx, 5) {
                rv.set(f.into());
                return;
            }
            if let Some(f) = v8::Function::builder_raw(cb_cs_get_prop_val)
                .data(ctx.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                ctx.set_index(scope, 5, f.into());
                rv.set(f.into());
            }
            return;
        }
        "getPropertyPriority" => {
            if let Some(f) = priv_get(scope, global, b"diting#g:csGetPropPrio").and_then(as_fn) {
                rv.set(f.into());
                return;
            }
            if let Some(f) =
                v8::Function::builder_raw(crate::webidl::core::v8_util::cb_ret_empty_str)
                    .constructor_behavior(v8::ConstructorBehavior::Throw)
                    .build(scope)
            {
                priv_set(scope, global, b"diting#g:csGetPropPrio", f.into());
                rv.set(f.into());
            }
            return;
        }
        "item" => {
            if let Some(f) = idx_fn(scope, ctx, 7) {
                rv.set(f.into());
                return;
            }
            if let Some(f) = v8::Function::builder_raw(cb_cs_item_checked)
                .data(ctx.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                ctx.set_index(scope, 7, f.into());
                rv.set(f.into());
            }
            return;
        }
        "setProperty" | "removeProperty" => {
            if let Some(f) = priv_get(scope, global, b"diting#g:csReadonlyThrow").and_then(as_fn) {
                rv.set(f.into());
                return;
            }
            if let Some(f) = v8::Function::builder_raw(cb_cs_readonly_throw)
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                priv_set(scope, global, b"diting#g:csReadonlyThrow", f.into());
                rv.set(f.into());
            }
            return;
        }
        "length" => {
            if is_empty_computed_style(scope, ctx) {
                return rv.set_uint32(0);
            }
            let extra = custom_props_len(scope, global, ctx) as usize;
            return rv.set(
                v8::Integer::new_from_unsigned(scope, (COMPUTED_PROPS_KEBAB.len() + extra) as u32)
                    .into(),
            );
        }
        "cssText" => return rv.set(cs_val_v8_str(scope, "").into()),
        "parentRule" => return rv.set_null(),
        _ => {}
    }

    if s.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && let Some(idx) = parse_canonical_uint(&s)
    {
        if is_empty_computed_style(scope, ctx) {
            rv.set_undefined();
            return;
        }
        if let Some(&kv) = COMPUTED_PROPS_KEBAB.get(idx) {
            rv.set(v8_str(scope, kv).into());
            return;
        }
        if let Some(cv) = custom_prop_at(scope, global, ctx, idx - COMPUTED_PROPS_KEBAB.len()) {
            rv.set(cv);
            return;
        }
        // Out-of-bounds integer index `style[i]` returns `undefined` (while
        // `style.item(i)` returns `""`), per WebIDL indexed getter rules.
        rv.set_undefined();
        return;
    }

    let mut kebab_buf = [0u8; 96];
    let kebab = prop_to_kebab_cow(&s, &mut kebab_buf);
    if let Some(hit) = try_lookup_prop_v8_fast(scope, ctx, &kebab) {
        rv.set(hit.into());
        return;
    }

    let val = lookup_prop_preparsed(scope, global, ctx, &s, &kebab);
    if !val.is_empty() || css_names_has(scope, global, prop) {
        rv.set(cs_val_v8_str(scope, &val).into());
        return;
    }
    let target = ensure_cs_style_target(scope, global, ctx);
    if target.has(scope, prop).unwrap_or(false) {
        rv_opt(&mut rv, target.get(scope, prop));
        return;
    }
    rv.set(cs_val_v8_str(scope, &val).into());
});

webidl_cb!(pub(crate) fn cb_cs_px_own_keys(scope, global, args, mut rv) {
    let ctx_opt = as_obj(args.get(0)).and_then(|t| ctx_from_target(scope, t, args.data()));
    let empty = ctx_opt.is_some_and(|ctx| is_empty_computed_style(scope, ctx));
    let custom_n = if empty {
        0
    } else {
        ctx_opt
            .map(|ctx| custom_props_len(scope, global, ctx))
            .unwrap_or(0)
    };
    let list_opt = priv_get_obj(scope, global, b"diting#g:cssNames")
        .and_then(|cn| get_prop(scope, cn, "list"))
        .and_then(as_arr);
    let extra_n = list_opt.map(|a| a.length()).unwrap_or(0);
    let base_n = if empty {
        0
    } else {
        COMPUTED_PROPS_KEBAB.len() as u32 + custom_n
    };
    let out = v8::Array::new(scope, (base_n + extra_n) as i32);
    for i in 0..base_n {
        let sv = v8_str(scope, &i.to_string());
        out.set_index(scope, i, sv.into());
    }
    if let Some(la) = list_opt {
        for j in 0..extra_n {
            if let Some(el) = la.get_index(scope, j) {
                out.set_index(scope, base_n + j, el);
            }
        }
    }
    rv.set(out.into());
});

webidl_cb!(pub(crate) fn cb_cs_px_gopd(scope, args, mut rv) -> Option<()> {
    let px_target = as_obj(args.get(0))?;
    let ctx = ctx_from_target(scope, px_target, args.data())?;
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_canonical_uint(&s) {
            if is_empty_computed_style(scope, ctx) {
                rv.set_undefined();
                return None;
            }
            let prop_val: Option<Local<v8::Value>> = COMPUTED_PROPS_KEBAB
                .get(idx)
                .map(|&s| v8_str(scope, s).into())
                .or_else(|| custom_prop_at(scope, global, ctx, idx - COMPUTED_PROPS_KEBAB.len()));
            if let Some(kv) = prop_val {
                let d = v8::Object::new(scope);
                set_prop(scope, d, "value", kv);
                set_bool(scope, d, "writable", false);
                set_bool(scope, d, "enumerable", true);
                set_bool(scope, d, "configurable", true);
                rv.set(d.into());
            } else {
                rv.set_undefined();
            }
            return None;
        }
        if css_names_has(scope, global, prop) {
            let val = lookup_prop(scope, global, ctx, &s);
            let d = v8::Object::new(scope);
            set_str(scope, d, "value", &val);
            set_bool(scope, d, "writable", true);
            set_bool(scope, d, "enumerable", !s.starts_with("epub"));
            set_bool(scope, d, "configurable", true);
            rv.set(d.into());
            return None;
        }
    }
    if let Ok(nm) = Local::<Name>::try_from(prop) {
        let target = ensure_cs_style_target(scope, global, ctx);
        rv_opt(&mut rv, target.get_own_property_descriptor(scope, nm));
    }
});

webidl_cb!(pub(crate) fn cb_cs_px_has(scope, args, mut rv) -> Option<()> {
    let px_target = as_obj(args.get(0))?;
    let ctx_opt = ctx_from_target(scope, px_target, args.data());
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_canonical_uint(&s) {
            let empty = ctx_opt.is_some_and(|ctx| is_empty_computed_style(scope, ctx));
            if empty {
                rv.set_bool(false);
                return None;
            }
            let total = COMPUTED_PROPS_KEBAB.len()
                + ctx_opt
                    .map(|ctx| custom_props_len(scope, global, ctx) as usize)
                    .unwrap_or(0);
            rv.set_bool(idx < total);
            return None;
        }
        if css_names_has(scope, global, prop) {
            rv.set_bool(true);
            return None;
        }
    }
    let has = match ctx_opt {
        Some(ctx) => ensure_cs_style_target(scope, global, ctx)
            .has(scope, prop)
            .unwrap_or(false),
        None => px_target.has(scope, prop).unwrap_or(false),
    };
    rv.set_bool(has);
});

webidl_cb!(pub(crate) fn cb_cs_px_get_proto(scope, args, mut rv) {
    if let Some(px_target) = as_obj(args.get(0)) {
        if let Some(ctx) = ctx_from_target(scope, px_target, args.data()) {
            if let Some(p) = ctx.get_index(scope, 6).filter(|v| v.is_object() && !v.is_null()) {
                rv.set(p);
                return;
            }
            let global = scope.get_current_context().global(scope);
            let target = ensure_cs_style_target(scope, global, ctx);
            if let Some(p) = target.get_prototype(scope) {
                rv.set(p);
                return;
            }
        } else if let Some(p) = px_target.get_prototype(scope) {
            rv.set(p);
            return;
        }
    }
    rv.set_null();
});

webidl_cb!(pub(crate) fn cb_get_computed_style(scope, args, mut rv) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Window",
        "getComputedStyle",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    // Capture the receiver Window's `CSSStyleDeclaration.prototype` BEFORE
    // WebIDL argument conversion (`pseudoElt.toString()`) so detaching or
    // navigating the receiver during conversion still preserves its realm.
    let recv_proto = if args.this().strict_equals(global.into()) {
        priv_get(scope, global, PRIV_CS_DEFAULT_PROTO)
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| {
                let p = get_prop(scope, global, "CSSStyleDeclaration")
                    .and_then(as_obj)
                    .and_then(|c| get_prop(scope, c, "prototype"))
                    .filter(|v| v.is_object() && !v.is_null());
                if let Some(rp) = p {
                    priv_set(scope, global, PRIV_CS_DEFAULT_PROTO, rp);
                }
                p
            })
    } else {
        get_prop(scope, args.this(), "CSSStyleDeclaration")
            .and_then(as_obj)
            .and_then(|c| get_prop(scope, c, "prototype"))
            .filter(|v| v.is_object() && !v.is_null())
    };
    let pseudo_opt = if args.length() < 2 {
        None
    } else {
        match normalize_pseudo_elt(scope, args.get(1)) {
            Ok(p) => p,
            Err(()) => return,
        }
    };
    let mut el = args.get(0);
    if !el.boolean_value(scope) {
        el = prop_obj(scope, global, "document")
            .and_then(|d| get_prop(scope, d, "body"))
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8::Object::new(scope).into());
    }
    let snapshot = get_snapshot_obj(scope, global, el, pseudo_opt.as_deref());
    let ctx = v8::Array::new(scope, 8);
    ctx.set_index(scope, 0, el);
    // ctx[1] (element's inline `style` target) stays lazy until actually needed!
    let pv: Local<v8::Value> = match &pseudo_opt {
        Some(ps) => v8_str(scope, ps).into(),
        None => v8::null(scope).into(),
    };
    ctx.set_index(scope, 2, pv);
    ctx.set_index(scope, 3, snapshot.into());
    if let Some(rp) = recv_proto {
        ctx.set_index(scope, 6, rp);
    }

    let px_target = v8::Object::new(scope);
    priv_set(scope, px_target, PRIV_CS_CTX, ctx.into());
    let handler = shared_cs_handler(scope, global);
    let px = crate::webidl::core::dispatch::new_platform_proxy(scope, px_target, handler);
    if pseudo_opt.is_none()
        && let (Some(eo), Some(cs_obj)) = (as_obj(el), px.and_then(as_obj)) {
            crate::webidl::anim::anim_transition::on_computed_style_flush(
                scope, global, eo, cs_obj,
            );
        }
    rv_opt(&mut rv, px);
});

pub fn install_computed_style(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if let Some(fn_v) = make_native_fn(scope, cb_get_computed_style, "getComputedStyle", 1, None) {
        set_prop(scope, global, "getComputedStyle", fn_v.into());
    }
}

/// Properties whose resolved `getComputedStyle` value depends on solved box
/// geometry (containing-block percentages, positioned insets, border-box
/// `transform-origin`/`perspective-origin`, resolved grid tracks, or used
/// width/height). Non-matching properties (`display`, `color`, `visibility`,
/// `overflow`, `opacity`, `z-index`, `position`, `pointer-events`, `font-size`,
/// etc.) resolve via style-only cascade without running a Taffy layout solve.
#[rustfmt::skip]
pub(crate) fn prop_needs_layout(kebab: &str) -> bool {
    matches!(
        kebab,
        "width" | "height" | "inline-size" | "block-size" | "client-width" | "client-height"
        | "offset-width" | "offset-height" | "left" | "top" | "right" | "bottom" | "inset"
        | "inset-block" | "inset-block-start" | "inset-block-end" | "inset-inline"
        | "inset-inline-start" | "inset-inline-end" | "margin" | "margin-top" | "margin-right"
        | "margin-bottom" | "margin-left" | "margin-block" | "margin-block-start"
        | "margin-block-end" | "margin-inline" | "margin-inline-start" | "margin-inline-end"
        | "padding" | "padding-top" | "padding-right" | "padding-bottom" | "padding-left"
        | "padding-block" | "padding-block-start" | "padding-block-end" | "padding-inline"
        | "padding-inline-start" | "padding-inline-end" | "transform-origin"
        | "-webkit-transform-origin" | "perspective-origin" | "-webkit-perspective-origin"
        | "grid-template-rows" | "grid-template-columns" | "grid-template" | "grid"
    )
}

pub(crate) fn unzoom_used_size(
    scope: &mut v8::PinScope<'_, '_>,
    snapshot: Local<'_, v8::Object>,
    used_kebab: &str,
    px: f64,
    z: f64,
) -> String {
    use super::computed_style::rendered_own_prop;
    let is_border_box =
        rendered_own_prop(scope, snapshot, "box-sizing").as_deref() == Some("border-box");
    let unzoomed_raw = if is_border_box {
        px / z
    } else {
        let parse_rp = |sc: &mut v8::PinScope<'_, '_>, k: &str| -> f64 {
            rendered_own_prop(sc, snapshot, k)
                .and_then(|v| v.strip_suffix("px")?.parse::<f64>().ok())
                .filter(|n| n.is_finite())
                .unwrap_or(0.0)
        };
        let bdr = |sc: &mut v8::PinScope<'_, '_>, side: &str| -> f64 {
            let st = rendered_own_prop(sc, snapshot, &format!("border-{side}-style"))
                .unwrap_or_default();
            if st == "none" || st == "hidden" {
                0.0
            } else {
                parse_rp(sc, &format!("border-{side}-width"))
            }
        };
        let edges = if used_kebab == "width" {
            parse_rp(scope, "padding-left")
                + parse_rp(scope, "padding-right")
                + bdr(scope, "left")
                + bdr(scope, "right")
        } else {
            parse_rp(scope, "padding-top")
                + parse_rp(scope, "padding-bottom")
                + bdr(scope, "top")
                + bdr(scope, "bottom")
        };
        (px + edges) / z - edges
    };
    let unzoomed = (unzoomed_raw.max(0.0) * 1000.0).round() / 1000.0;
    if unzoomed == 0.0 {
        "0px".to_string()
    } else if unzoomed.fract() == 0.0 {
        format!("{}px", unzoomed as i64)
    } else {
        format!("{unzoomed}px")
    }
}
