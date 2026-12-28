//! Scroll Promises (`Promise<{ interrupted: boolean }>`), containing-block
//! traversal for `scrollIntoView()`, and stylesheet-aware
//! `contain` / `transform-style` / `scroll-behavior` lookups.

use v8::{Local, Value};

use crate::webidl::core::convert::throw_type_error;
use crate::webidl::crypto::crypto_keys::set_bool;
use crate::webidl::dom::domcore_elem_box::is_viewport_root;
use crate::webidl::dom::intersection_geom::cs_str;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};

fn smooth_resolvers_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "__diting_smooth_resolvers");
    v8::Private::for_api(scope, Some(k))
}

fn smooth_target_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "__diting_smooth_target");
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn make_scroll_result_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    interrupted: bool,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    set_bool(scope, o, "interrupted", interrupted);
    o
}

pub(crate) fn make_resolved_scroll_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    interrupted: bool,
) -> Option<Local<'s, v8::Promise>> {
    let resolver = v8::PromiseResolver::new(scope)?;
    let res = make_scroll_result_obj(scope, interrupted);
    let _ = resolver.resolve(scope, res.into());
    Some(resolver.get_promise(scope))
}

pub(crate) fn make_rejected_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    exc: Local<'_, Value>,
) -> Option<Local<'s, v8::Promise>> {
    let resolver = v8::PromiseResolver::new(scope)?;
    let _ = resolver.reject(scope, exc);
    Some(resolver.get_promise(scope))
}

pub(crate) fn make_type_error_rejected_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    msg: &str,
) -> Option<Local<'s, v8::Promise>> {
    let m = v8_str(scope, msg);
    let err = v8::Exception::type_error(scope, m);
    make_rejected_promise(scope, err)
}

pub(super) fn set_smooth_target(
    scope: &mut v8::PinScope<'_, '_>,
    scroller: Local<'_, v8::Object>,
    tx: f64,
    ty: f64,
) {
    let arr = v8::Array::new(scope, 2);
    arr.set_index(scope, 0, v8::Number::new(scope, tx).into());
    arr.set_index(scope, 1, v8::Number::new(scope, ty).into());
    let tk = smooth_target_key(scope);
    let _ = scroller.set_private(scope, tk, arr.into());
}

pub(super) fn clear_smooth_target(
    scope: &mut v8::PinScope<'_, '_>,
    scroller: Local<'_, v8::Object>,
) {
    let tk = smooth_target_key(scope);
    let _ = scroller.delete_private(scope, tk);
}

pub(super) fn matches_active_smooth_target(
    scope: &mut v8::PinScope<'_, '_>,
    scroller: Local<'_, v8::Object>,
    tx: f64,
    ty: f64,
) -> bool {
    let tk = smooth_target_key(scope);
    let Some(arr) = scroller
        .get_private(scope, tk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return false;
    };
    let (Some(cx), Some(cy)) = (
        arr.get_index(scope, 0).and_then(|v| v.number_value(scope)),
        arr.get_index(scope, 1).and_then(|v| v.number_value(scope)),
    ) else {
        return false;
    };
    (tx - cx).abs() <= 0.5 && (ty - cy).abs() <= 0.5
}

pub(super) fn push_smooth_entry(
    scope: &mut v8::PinScope<'_, '_>,
    scroller: Local<'_, v8::Object>,
    entry: Local<'_, Value>,
) {
    let rk = smooth_resolvers_key(scope);
    let arr = scroller
        .get_private(scope, rk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| {
            let a = v8::Array::new(scope, 0);
            let _ = scroller.set_private(scope, rk, a.into());
            a
        });
    let len = arr.length();
    arr.set_index(scope, len, entry);
}

/// Creates a `{ promise, resolve }` pair via `Promise.withResolvers()` so the
/// `resolve` callback can be stored safely in V8 private arrays without `unsafe`.
pub(crate) fn new_deferred_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Promise>, Local<'s, v8::Function>)> {
    let p_ctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let wr = call_method(scope, p_ctor, "withResolvers", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let prom =
        get_prop(scope, wr, "promise").and_then(|v| Local::<v8::Promise>::try_from(v).ok())?;
    let res =
        get_prop(scope, wr, "resolve").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    Some((prom, res))
}

pub(crate) fn resolve_scroll_fn(
    scope: &mut v8::PinScope<'_, '_>,
    resolve_fn: Local<'_, v8::Function>,
    interrupted: bool,
) {
    let obj = make_scroll_result_obj(scope, interrupted);
    let undef = v8::undefined(scope);
    let _ = resolve_fn.call(scope, undef.into(), &[obj.into()]);
}

pub(super) fn settle_smooth_resolvers(
    scope: &mut v8::PinScope<'_, '_>,
    scroller: Local<'_, v8::Object>,
    interrupted: bool,
) {
    let rk = smooth_resolvers_key(scope);
    let Some(arr) = scroller
        .get_private(scope, rk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let _ = scroller.delete_private(scope, rk);
    let len = arr.length();
    for i in 0..len {
        let Some(entry) = arr.get_index(scope, i) else {
            continue;
        };
        if let Ok(pair) = Local::<v8::Array>::try_from(entry) {
            // Multi-scroller scrollIntoView group entry: [resolve_fn, [remaining, interrupted]]
            let Some(res_v) = pair.get_index(scope, 0) else {
                continue;
            };
            let Some(state) = pair
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                continue;
            };
            let mut any_int = state
                .get_index(scope, 1)
                .is_some_and(|v| v.boolean_value(scope));
            if interrupted {
                any_int = true;
                let tv = v8::Boolean::new(scope, true);
                state.set_index(scope, 1, tv.into());
            }
            let rem = state
                .get_index(scope, 0)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(1)
                - 1;
            let rv_i = v8::Integer::new(scope, rem.max(0));
            state.set_index(scope, 0, rv_i.into());
            if rem <= 0
                && let Ok(res_fn) = Local::<v8::Function>::try_from(res_v)
            {
                resolve_scroll_fn(scope, res_fn, any_int);
            }
        } else if let Ok(res_fn) = Local::<v8::Function>::try_from(entry) {
            resolve_scroll_fn(scope, res_fn, interrupted);
        }
    }
}

pub(super) fn is_scroller_detached(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    scroller: Local<'_, v8::Object>,
) -> bool {
    !is_viewport_root(scope, scroller)
        && !super::cross_frame::is_el_connected_any_frame(scope, global, scroller)
}

/// Scans matching stylesheet rules + inline style on `el` for a single CSS property.
pub(crate) fn scan_elem_css_prop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    kebab: &str,
) -> String {
    let mut found = String::new();
    let doc = get_prop(scope, el, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .or_else(|| get_prop(scope, global, "document"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let pk = v8_str(scope, kebab);
    let scan_sheet_rules =
        |sc: &mut v8::PinScope<'_, '_>, sh: Local<'_, v8::Object>, found: &mut String| {
            let Some(rules) =
                get_prop(sc, sh, "cssRules").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let rlen = get_prop(sc, rules, "length")
                .and_then(|v| v.uint32_value(sc))
                .unwrap_or(0)
                .min(256);
            for ri in 0..rlen {
                let Some(rule) = rules
                    .get_index(sc, ri)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let Some(st) =
                    get_prop(sc, rule, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                // Check rule.style in pure Rust BEFORE `el.matches(sel)` so
                // unrelated rules never invoke JS property lookups or selector matching.
                let val_opt = if let Some(rust_hit) =
                    crate::webidl::cssom::css_decl::with_decl_state(sc, st, |ds| {
                        ds.entries
                            .iter()
                            .rev()
                            .find(|(k, _, _)| k == kebab)
                            .map(|(_, v, _)| v.trim().to_string())
                            .filter(|s| !s.is_empty())
                    }) {
                    rust_hit
                } else {
                    call_method(sc, st, "getPropertyValue", &[pk.into()])
                        .map(|v| v.to_rust_string_lossy(sc).trim().to_string())
                        .filter(|s| !s.is_empty())
                };
                let Some(v) = val_opt else {
                    continue;
                };
                let Some(sel) = get_prop(sc, rule, "selectorText").filter(|v| v.is_string()) else {
                    continue;
                };
                let matched = {
                    v8::tc_scope!(let tc, sc);
                    call_method(tc, el, "matches", &[sel]).is_some_and(|v| v.boolean_value(tc))
                };
                if matched {
                    *found = v;
                }
            }
        };
    let mut scanned_any = false;
    if let Some(sheets) = doc
        .and_then(|d| get_prop(scope, d, "styleSheets"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let slen = get_prop(scope, sheets, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(64);
        for si in 0..slen {
            if let Some(sh) = sheets
                .get_index(scope, si)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                scanned_any = true;
                scan_sheet_rules(scope, sh, &mut found);
            }
        }
    }
    if !scanned_any && let Some(d) = doc {
        let q = v8_str(scope, "style");
        if let Some(styles) = call_method(scope, d, "querySelectorAll", &[q.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let slen = get_prop(scope, styles, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0)
                .min(64);
            for si in 0..slen {
                if let Some(sh) = styles
                    .get_index(scope, si)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|se| get_prop(scope, se, "sheet"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    scan_sheet_rules(scope, sh, &mut found);
                }
            }
        }
    }
    if let Some(st) =
        get_prop(scope, el, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        && let Some(v) = call_method(scope, st, "getPropertyValue", &[pk.into()])
            .map(|v| v.to_rust_string_lossy(scope).trim().to_string())
            .filter(|s| !s.is_empty())
    {
        found = v;
    }
    found
}

fn cs_get_prop(scope: &mut v8::PinScope<'_, '_>, cs: Local<'_, v8::Object>, prop: &str) -> String {
    let pk = v8_str(scope, prop);
    call_method(scope, cs, "getPropertyValue", &[pk.into()])
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope).trim().to_string())
        .unwrap_or_default()
}

fn fixed_cb_contain_matches(contain: &str) -> bool {
    contain
        .split_whitespace()
        .any(|t| matches!(t, "paint" | "layout" | "strict" | "content"))
}

fn fixed_cb_will_change_matches(wc: &str) -> bool {
    wc.split(|c: char| c == ',' || c.is_whitespace()).any(|t| {
        matches!(
            t,
            "transform"
                | "perspective"
                | "filter"
                | "backdrop-filter"
                | "contain"
                | "transform-style"
        )
    })
}

/// True if `el` establishes a containing block for `position: fixed` descendants.
/// Uses direct Rust `ComputedStyle` reads for connected main-document elements
/// (all 7 properties are modeled in `diting_css` / `cssom_value`), falling back
/// to `cs_opt` and only crawling JS `styleSheets` when neither provides a value
/// (hostless standalone realms).
pub(crate) fn establishes_fixed_cb_full(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    cs_opt: Option<Local<'_, v8::Object>>,
) -> bool {
    let connected_nid = crate::dom_wrapper::dom_node_nid(scope, el)
        .filter(|&n| n >= 0)
        .filter(|&n| {
            crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(n)).unwrap_or(false)
        });
    if let Some(nid) = connected_nid
        && let Some(res) = crate::layout_host::with_layout_host(scope, |h| {
            for prop in [
                "transform|style_only",
                "perspective|style_only",
                "filter|style_only",
                "backdrop-filter|style_only",
            ] {
                let v = h.computed_style_prop(nid, prop);
                if !v.is_empty() && v != "none" {
                    return true;
                }
            }
            if h.computed_style_prop(nid, "transform-style|style_only") == "preserve-3d" {
                return true;
            }
            if fixed_cb_contain_matches(&h.computed_style_prop(nid, "contain|style_only")) {
                return true;
            }
            fixed_cb_will_change_matches(&h.computed_style_prop(nid, "will-change|style_only"))
        })
    {
        return res;
    }
    let mut have_contain = false;
    let mut have_ts = false;
    if let Some(cs) = cs_opt {
        for prop in ["transform", "perspective", "filter", "backdrop-filter"] {
            let v = cs_get_prop(scope, cs, prop);
            if !v.is_empty() && v != "none" {
                return true;
            }
        }
        let ts = cs_get_prop(scope, cs, "transform-style");
        if !ts.is_empty() {
            have_ts = true;
            if ts == "preserve-3d" {
                return true;
            }
        }
        let contain = cs_get_prop(scope, cs, "contain");
        if !contain.is_empty() {
            have_contain = true;
            if fixed_cb_contain_matches(&contain) {
                return true;
            }
        }
        let wc = cs_get_prop(scope, cs, "will-change");
        if fixed_cb_will_change_matches(&wc) {
            return true;
        }
    }
    if !have_contain {
        let contain = scan_elem_css_prop(scope, global, el, "contain");
        if fixed_cb_contain_matches(&contain) {
            return true;
        }
    }
    if !have_ts {
        let ts = scan_elem_css_prop(scope, global, el, "transform-style");
        if ts == "preserve-3d" {
            return true;
        }
    }
    false
}

pub(super) fn has_smooth_scroll_behavior_elem(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    styled_el: Local<'_, v8::Object>,
) -> bool {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, styled_el).filter(|&n| n >= 0) {
        let arg_opt = if crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(nid))
            == Some(true)
        {
            Some("scroll-behavior|style_only".to_string())
        } else {
            crate::webidl::dom::domcore_elem_box::resolve_iframe_vp_cached(scope, global, styled_el)
                .map(|(w, h, no_scroll)| {
                    if no_scroll {
                        format!("scroll-behavior|vp={w},{h},noscroll|style_only")
                    } else {
                        format!("scroll-behavior|vp={w},{h}|style_only")
                    }
                })
        };
        if let Some(arg) = arg_opt
            && let Some(sb) =
                crate::layout_host::with_layout_host(scope, |h| h.computed_style_prop(nid, &arg))
            && !sb.is_empty()
        {
            return sb.eq_ignore_ascii_case("smooth");
        }
    }
    let own_win = get_prop(scope, styled_el, "ownerDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "defaultView"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let cs_val = {
        v8::tc_scope!(let tc, scope);
        let cs = own_win
            .and_then(|w| call_method(tc, w, "getComputedStyle", &[styled_el.into()]))
            .or_else(|| call_global(tc, global, "getComputedStyle", &[styled_el.into()]));
        cs.and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|cs| cs_str(tc, cs, "scrollBehavior"))
            .unwrap_or_default()
    };
    if !cs_val.is_empty() {
        return cs_val.eq_ignore_ascii_case("smooth");
    }
    scan_elem_css_prop(scope, global, styled_el, "scroll-behavior").eq_ignore_ascii_case("smooth")
}

pub(crate) enum ContainingBlock<'s> {
    Element(Local<'s, v8::Object>),
    Root,
    Viewport,
}

fn elem_computed_style<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let own_win = get_prop(scope, el, "ownerDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "defaultView"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(w) = own_win
        && let Some(cs) = call_method(scope, w, "getComputedStyle", &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(cs);
    }
    call_global(scope, global, "getComputedStyle", &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

/// Walks one containing-block step upward from `el` using `parent_fn`.
pub(crate) fn containing_block_step<'s, F>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    doc_root: Option<Local<'_, v8::Object>>,
    parent_fn: F,
) -> ContainingBlock<'s>
where
    F: Fn(&mut v8::PinScope<'s, '_>, Local<'_, v8::Object>) -> Option<Local<'s, v8::Object>>,
{
    let el_pos = {
        v8::tc_scope!(let tc, scope);
        elem_computed_style(tc, global, el)
            .map(|cs| cs_get_prop(tc, cs, "position"))
            .unwrap_or_else(|| "static".to_string())
    };
    let is_fixed = el_pos == "fixed";
    let is_abs = el_pos == "absolute";

    let mut cur = parent_fn(scope, el);
    for _ in 0..512 {
        let Some(anc) = cur else {
            return if is_fixed {
                ContainingBlock::Viewport
            } else {
                ContainingBlock::Root
            };
        };
        if doc_root.is_some_and(|r| r.strict_equals(anc.into())) {
            return if is_fixed {
                ContainingBlock::Viewport
            } else {
                ContainingBlock::Root
            };
        }
        let cs_opt = elem_computed_style(scope, global, anc);
        let disp = cs_opt
            .map(|cs| cs_get_prop(scope, cs, "display"))
            .unwrap_or_default();
        if disp != "contents" {
            let qualifies = if is_fixed {
                establishes_fixed_cb_full(scope, global, anc, cs_opt)
            } else if is_abs {
                let pos = cs_opt
                    .map(|cs| cs_get_prop(scope, cs, "position"))
                    .unwrap_or_default();
                (!pos.is_empty() && pos != "static")
                    || establishes_fixed_cb_full(scope, global, anc, cs_opt)
            } else {
                true
            };
            if qualifies {
                return ContainingBlock::Element(anc);
            }
        }
        cur = parent_fn(scope, anc).filter(|n| !n.strict_equals(anc.into()));
    }
    if is_fixed {
        ContainingBlock::Viewport
    } else {
        ContainingBlock::Root
    }
}

/// WebIDL overload validation for `{Element,Window}.{scroll, scrollTo, scrollBy}`.
pub(crate) fn parse_scroll_args_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    iface: &str,
    method: &str,
) -> Option<(Local<'s, Value>, Local<'s, Value>, String)> {
    let argc = args.length();
    if argc == 0 {
        let u = v8::undefined(scope);
        return Some((u.into(), u.into(), "auto".to_string()));
    }
    if argc == 1 {
        let x = args.get(0);
        if x.is_undefined() || x.is_null() {
            let u = v8::undefined(scope);
            return Some((u.into(), u.into(), "auto".to_string()));
        }
        if !x.is_object() {
            throw_type_error(
                scope,
                &format!(
                    "Failed to execute '{method}' on '{iface}': The provided value is not of type 'ScrollToOptions'."
                ),
            );
            return None;
        }
        let xo = Local::<v8::Object>::try_from(x).ok()?;
        let bk = v8_str(scope, "behavior");
        let bv = xo.get(scope, bk.into())?;
        let mut behavior = "auto".to_string();
        if !bv.is_undefined() {
            let bs = bv.to_string(scope)?.to_rust_string_lossy(scope);
            if !matches!(bs.as_str(), "auto" | "instant" | "smooth") {
                throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute '{method}' on '{iface}': Failed to read the 'behavior' property from 'ScrollToOptions': The provided value '{bs}' is not a valid enum value of type ScrollBehavior."
                    ),
                );
                return None;
            }
            behavior = bs;
        }
        let lk = v8_str(scope, "left");
        let left = xo.get(scope, lk.into())?;
        let tk = v8_str(scope, "top");
        let top = xo.get(scope, tk.into())?;
        return Some((left, top, behavior));
    }
    Some((args.get(0), args.get(1), "auto".to_string()))
}

pub(crate) type ScrollCoordsResult<'s> =
    Result<(Option<f64>, Option<f64>, String), Option<Local<'s, Value>>>;

pub(crate) fn eval_scroll_coords<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    iface: &str,
    method: &str,
) -> ScrollCoordsResult<'s> {
    v8::tc_scope!(let tc, scope);
    let Some((left, top, behavior)) = parse_scroll_args_for(tc, args, iface, method) else {
        let exc = tc.exception();
        diting_runtime::tc_reset_safe!(tc);
        return Err(exc);
    };
    let left_num = if !left.is_undefined() {
        let Some(n) = left.number_value(tc) else {
            let exc = tc.exception();
            diting_runtime::tc_reset_safe!(tc);
            return Err(exc);
        };
        Some(if n.is_finite() { n } else { 0.0 })
    } else {
        None
    };
    let top_num = if !top.is_undefined() {
        let Some(n) = top.number_value(tc) else {
            let exc = tc.exception();
            diting_runtime::tc_reset_safe!(tc);
            return Err(exc);
        };
        Some(if n.is_finite() { n } else { 0.0 })
    } else {
        None
    };
    Ok((left_num, top_num, behavior))
}
