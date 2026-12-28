//! Native Rust V8 replacement for `EXTRA_CSP_DOM_HOOK_JS`:
//! - Raw-HTML `<meta http-equiv="Content-Security-Policy">` parser for iframes
//! - `_elementSheet` hiding for CSP-blocked `<style>` elements
//! - `op_csp_allows_inline` style/script targeting + exact HTML line/col propagation
//! - `op_csp_allows_url` checked-stylesheet URL tracking
//! - `CSSStyleDeclaration.prototype.{cssText,setProperty,removeProperty}` CSSOM depth guard
//! - `op_csp_check_element` `style-attr` / `script-attr` deduplication & denial tracking
//! - `Element.prototype.setAttribute` target propagation for `on*` and `style`
//! - `Node.prototype.cloneNode` CSSOM-clone tracking
//! - Adopted/parser `[style]`, `<link rel="stylesheet">`, `<link rel="prefetch">`,
//!   `<object>`/`<embed>`, and `op_fetch_url_sync` post-redirect enforcement.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, as_set, cb_noop, idx_fn, idx_map, idx_obj, idx_set, priv_get,
    priv_get_fn, priv_get_obj, priv_set, priv_set_bool, promise_resolve, prop_arr, prop_bool,
    prop_fn, prop_i32, prop_obj, prop_str, prop_u32, set_prop_bool, set_prop_i32, set_prop_str,
    webidl_cb,
};
use std::cell::Cell;

use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_core::{get_own_desc, obj_helpers};
use crate::webidl::finalize::finalize_window::{RawCb, define_accessor, make_native_fn};
use crate::webidl::security::csp_report::{get_priv, set_priv};
use crate::webidl::worker::worker_core::call_method;
use v8::{Local, Name};

use super::fetch_hook::{
    SimpleFetchReq, call_orig_fetch_simple, cb_op_fetch_url_sync_wrap, cb_scan_prefetch_subtree,
    def_hidden_ro, elem_attr_str, elem_has_attr, elem_tag_lower, is_http_url, mk_rt_fn, nonce_of,
    op_check_el, parse_reporting_endpoints, post_json_report, qsa_objs, resolve_url_str,
    truthy_str, val_or_empty_str,
};

pub(super) const PRIV_DOM_HOOK_STATE: &str = "diting:extra_csp_dom_state";

const IDX_OPS: u32 = 0;
const IDX_ORIG_ALLOWS_INLINE: u32 = 1;
const IDX_SWEPT_STYLE_RESULTS: u32 = 2;
const IDX_CHECKED_STYLE_URLS: u32 = 3;
const IDX_CHECKED_HANDLER_SAMPLES: u32 = 4;

pub(super) const DOM_HOOK_REFS: [RawCb; 12] = [
    cb_element_sheet_wrap,
    cb_allows_inline_wrap,
    cb_allows_url_wrap,
    cb_cssom_css_text_set,
    cb_cssom_method_wrap,
    cb_check_element_wrap,
    cb_noop,
    cb_clone_node_wrap,
    cb_obj_redirect_then,
    cb_scan_inserted_subtree_for_csp,
    cb_sweep_parser_csp,
    cb_dcl_sweep,
];

thread_local! {
    static CSSOM_STYLE_DEPTH: Cell<u32> = const { Cell::new(0) };
    static STYLE_ATTR_CHECK_DEPTH: Cell<u32> = const { Cell::new(0) };
    static LAST_STYLE_ATTR_BLOCKED: Cell<bool> = const { Cell::new(false) };
    static IN_SET_ATTR_HANDLER_CHECK: Cell<bool> = const { Cell::new(false) };
}

struct CssomStyleGuard;
impl Drop for CssomStyleGuard {
    fn drop(&mut self) {
        CSSOM_STYLE_DEPTH.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

struct StyleAttrCheckGuard;
impl Drop for StyleAttrCheckGuard {
    fn drop(&mut self) {
        STYLE_ATTR_CHECK_DEPTH.with(|c| c.set(c.get().saturating_sub(1)));
        LAST_STYLE_ATTR_BLOCKED.with(|c| c.set(false));
    }
}

struct SetAttrHandlerGuard;
impl Drop for SetAttrHandlerGuard {
    fn drop(&mut self) {
        IN_SET_ATTR_HANDLER_CHECK.with(|c| c.set(false));
    }
}

fn is_foreign_owner_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let Some(od) = get_prop(scope, el, "ownerDocument").filter(|v| v.boolean_value(scope)) else {
        return false;
    };
    !prop_obj(scope, global, "document").is_some_and(|doc| od.strict_equals(doc.into()))
}

fn has_doc_csp(scope: &mut v8::PinScope<'_, '_>, ops: Local<'_, v8::Object>) -> bool {
    prop_fn(scope, ops, "op_csp_get_serialized")
        .and_then(|f| f.call(scope, ops.into(), &[]))
        .is_some_and(|v| v.boolean_value(scope))
}

fn doc_base_or_loc_href(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> String {
    let base = prop_obj(scope, global, "document")
        .map(|d| truthy_str(scope, d, "baseURI"))
        .unwrap_or_default();
    if !base.is_empty() {
        return base;
    }
    prop_obj(scope, global, "location")
        .map(|l| truthy_str(scope, l, "href"))
        .unwrap_or_default()
}

fn set_contains_val(
    scope: &mut v8::PinScope<'_, '_>,
    set_obj: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> bool {
    if let Some(s) = as_set(set_obj) {
        s.has(scope, val).unwrap_or(false)
    } else {
        call_method(scope, set_obj, "has", &[val]).is_some_and(|v| v.boolean_value(scope))
    }
}

fn flush_csp_for_el(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    args: &[Local<'_, v8::Value>],
) {
    if let Some(f) =
        crate::webidl::core::v8_util::priv_get_fn(scope, global, b"diting#g:flushCspViolations")
    {
        let _ = f.call(scope, global.into(), args);
    }
}

// ============================================================================
// 1. `_elementSheet`, `op_csp_allows_inline`, `op_csp_allows_url`
// ============================================================================

webidl_cb!(fn cb_element_sheet_wrap(scope, global, args, mut rv) -> Option<()> {
    let orig = as_fn(args.data())?;
    if let Some(el) = as_obj(args.get(0)) {
        if !prop_bool(scope, el, "_ditingStyleCspChecked")
            && truthy_str(scope, el, "tagName").eq_ignore_ascii_case("style")
            && let Some(ops) = prop_obj(scope, global, "_OPS")
                && has_doc_csp(scope, ops) {
                    let nonce_s = prop_str(scope, el, "nonce")
                        .filter(|s| !s.is_empty())
                        .unwrap_or_default();
                    let nonce = v8_str(scope, &nonce_s);
                    let txt = get_prop(scope, el, "textContent")
                        .filter(|v| v.is_string())
                        .unwrap_or_else(|| v8_str(scope, "").into());
                    let kv = v8_str(scope, "style");
                    let _ = call_method(
                        scope,
                        ops,
                        "op_csp_allows_inline",
                        &[kv.into(), nonce.into(), txt],
                    );
                    flush_csp_for_el(scope, global, &[]);
                }
        if prop_bool(scope, el, "_ditingCspBlockedStyle") {
            rv.set_null();
            return None;
        }
    }
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    rv_opt(&mut rv, orig.call(scope, args.this().into(), &fwd));
});

webidl_cb!(fn cb_allows_inline_wrap(scope, global, args, mut rv) -> Option<()> {
    let state = as_arr(args.data())?;
    let (Some(ops), Some(orig)) = (
        idx_obj(scope, state, IDX_OPS),
        idx_fn(scope, state, IDX_ORIG_ALLOWS_INLINE),
    ) else {
        return None;
    };
    if !has_doc_csp(scope, ops) {
        rv.set_bool(true);
        return None;
    }
    let (kind_v, nonce_v, source_v) = (args.get(0), args.get(1), args.get(2));
    let kind_s = if kind_v.is_string() {
        kind_v.to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let src_str = val_or_empty_str(scope, source_v);

    if kind_s == "style"
        && let Some(swept) = idx_map(scope, state, IDX_SWEPT_STYLE_RESULTS) {
            let sk = v8_str(scope, &src_str);
            if let Some(q) = swept.get(scope, sk.into()).and_then(as_arr).filter(|a| a.length() > 0)
                && let Some(prev_ok) = call_method(scope, q.into(), "shift", &[]) {
                    if q.length() == 0 {
                        let _ = swept.delete(scope, sk.into());
                    }
                    rv.set(prev_ok);
                    return None;
                }
        }

    let mut matched: Option<Local<v8::Object>> = None;
    if (kind_s == "style" || kind_s == "script")
        && let Some(doc) = prop_obj(scope, global, "document") {
            v8::tc_scope!(let tc, scope);
            let flag = if kind_s == "style" {
                "_ditingStyleCspChecked"
            } else {
                "_ditingInlineScriptCspChecked"
            };
            let els = qsa_objs(tc, doc, &kind_s);
            for &el in &els {
                if !prop_bool(tc, el, flag) && truthy_str(tc, el, "textContent") == src_str {
                    matched = Some(el);
                    break;
                }
            }
            // Also search open and closed shadow trees for matching `<style>`/`<script>`.
            if matched.is_none() {
                let mut roots = vec![doc];
                let mut seen_roots = 0usize;
                while let Some(root) = roots.pop() {
                    if seen_roots >= 256 {
                        break;
                    }
                    seen_roots += 1;
                    let all = qsa_objs(tc, root, "*");
                    for el in all {
                        if let Some(sr) = get_prop(tc, el, "_shadowRoot")
                            .filter(|v| v.is_object() && !v.is_null())
                            .and_then(as_obj)
                        {
                            for s_el in qsa_objs(tc, sr, &kind_s) {
                                if !prop_bool(tc, s_el, flag)
                                    && truthy_str(tc, s_el, "textContent") == src_str
                                {
                                    matched = Some(s_el);
                                    break;
                                }
                            }
                            if matched.is_some() {
                                break;
                            }
                            roots.push(sr);
                        }
                    }
                    if matched.is_some() {
                        break;
                    }
                }
            }
            if matched.is_none() && kind_s == "style" {
                matched = els.into_iter().find(|&el| !prop_bool(tc, el, flag));
            }
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
        }

    let eff_kind = if kind_s == "script"
        && matched.is_some_and(|m| prop_bool(scope, m, "_ditingNonParserScript"))
    {
        v8_str(scope, "script-dynamic-inline").into()
    } else {
        kind_v
    };

    let ok_val = orig.call(scope, ops.into(), &[eff_kind, nonce_v, source_v])?;
    let ok_bool = ok_val.boolean_value(scope);
    if let Some(m) = matched {
        v8::tc_scope!(let tc, scope);
        let flag = if kind_s == "style" { "_ditingStyleCspChecked" } else { "_ditingInlineScriptCspChecked" };
        set_prop_bool(tc, m, flag, true);
        if kind_s == "style" && !ok_bool {
            set_prop_bool(tc, m, "_ditingCspBlockedStyle", true);
        }
        priv_set(tc, global, b"diting#g:nextSpvTarget", m.into());
        if kind_s == "style"
            && let Some(loc_v) =
                priv_get_obj(tc, global, b"diting#g:parserStylePos")
                    .and_then(|pm| {
                let nid = crate::dom_wrapper::dom_node_nid(tc, m).filter(|&n| n != 0)?;
                let nid_v: Local<v8::Value> = v8::Integer::new(tc, nid).into();
                pm.get(tc, nid_v).filter(|v| v.boolean_value(tc))
            }) {
                priv_set(tc, global, b"diting#g:nextSpvLoc", loc_v);
            }
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
    rv.set(ok_val);
});

webidl_cb!(fn cb_allows_url_wrap(scope, args, mut rv) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let (Some(ops), Some(orig)) = (idx_obj(scope, cfg, 0), idx_fn(scope, cfg, 1)) else {
        return None;
    };
    let (kind_v, url_v, extra_v) = (args.get(0), args.get(1), args.get(2));
    if kind_v.is_string()
        && kind_v.to_rust_string_lossy(scope) == "style"
        && url_v.boolean_value(scope)
        && let (Some(set), Some(us)) = (idx_set(scope, cfg, 2), url_v.to_string(scope)) {
            let _ = set.add(scope, us.into());
        }
    rv_opt(&mut rv, orig.call(scope, ops.into(), &[kind_v, url_v, extra_v]));
});

// ============================================================================
// 2. CSSOM depth guards + `op_csp_check_element` + `Element.prototype.setAttribute`
// ============================================================================

webidl_cb!(fn cb_cssom_css_text_set(scope, args, mut rv) -> Option<()> {
    let orig_set = as_fn(args.data())?;
    CSSOM_STYLE_DEPTH.with(|c| c.set(c.get().saturating_add(1)));
    let _g = CssomStyleGuard;
    rv_opt(&mut rv, orig_set.call(scope, args.this().into(), &[args.get(0)]));
});

webidl_cb!(fn cb_cssom_method_wrap(scope, args, mut rv) -> Option<()> {
    let orig_m = as_fn(args.data())?;
    CSSOM_STYLE_DEPTH.with(|c| c.set(c.get().saturating_add(1)));
    let _g = CssomStyleGuard;
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    rv_opt(&mut rv, orig_m.call(scope, args.this().into(), &fwd));
});

webidl_cb!(fn cb_check_element_wrap(scope, args, mut rv) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let (Some(ops), Some(orig)) = (idx_obj(scope, cfg, 0), idx_fn(scope, cfg, 1)) else {
        return None;
    };
    let (kind_v, url_v, extra_v) = (args.get(0), args.get(1), args.get(2));
    let kind_s = if kind_v.is_string() {
        kind_v.to_rust_string_lossy(scope)
    } else {
        String::new()
    };

    if kind_s == "style-attr" && CSSOM_STYLE_DEPTH.with(|c| c.get() > 0) {
        rv.set_bool(true);
        return None;
    }
    if kind_s == "script-attr" && !IN_SET_ATTR_HANDLER_CHECK.with(|c| c.get()) {
        let mut sample = val_or_empty_str(scope, extra_v);
        if sample.starts_with('\0') {
            let parts: Vec<&str> = sample.split('\0').collect();
            if parts.len() >= 5 {
                sample = parts[4..].join("\0");
            }
        }
        if let Some(map) = idx_map(scope, cfg, 2) {
            let sk = v8_str(scope, &sample);
            if let Some(prev) = map.get(scope, sk.into()).filter(|v| !v.is_undefined()) {
                rv.set(prev);
                return None;
            }
        }
    }
    let ok_val = orig.call(scope, ops.into(), &[kind_v, url_v, extra_v])?;
    if kind_s == "style-attr"
        && STYLE_ATTR_CHECK_DEPTH.with(|c| c.get() > 0)
        && !ok_val.boolean_value(scope)
    {
        LAST_STYLE_ATTR_BLOCKED.with(|c| c.set(true));
    }
    rv.set(ok_val);
});

pub(super) fn is_cssom_style_depth_active() -> bool {
    CSSOM_STYLE_DEPTH.with(|c| c.get() > 0)
}

fn resolve_dom_hook_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Array>)> {
    let cur = scope.get_current_context().global(scope);
    if let Some(st) = get_priv(scope, cur, PRIV_DOM_HOOK_STATE).and_then(as_arr) {
        return Some((cur, st));
    }
    if crate::dom_wrapper::has_child_iframes(scope)
        && let Some(top) =
            crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, cur)
        && let Some(st) = get_priv(scope, top, PRIV_DOM_HOOK_STATE).and_then(as_arr)
    {
        return Some((top, st));
    }
    None
}

use crate::webidl::dom::domcore_elem_attr::CspSetAttrState;

/// Folded CSP `style`/`on*` pre-hook invoked directly from native
/// `Element.prototype.setAttribute`, keeping `FAST_EL_SET_ATTR` intact.
fn set_attr_csp_before<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    n_s: &str,
    val_arg: Local<'_, v8::Value>,
) -> Option<Option<CspSetAttrState<'s>>> {
    let Some((csp_global, state)) = resolve_dom_hook_state(scope) else {
        return Some(None);
    };
    let is_style = n_s.eq_ignore_ascii_case("style");
    if is_style && CSSOM_STYLE_DEPTH.with(|c| c.get() > 0) {
        set_prop_bool(scope, this, "_ditingStyleAttrChecked", true);
        set_prop_bool(scope, this, "_ditingClonedCssom", true);
        return Some(None);
    }
    if is_style {
        set_prop_bool(scope, this, "_ditingClonedCssom", false);
        let prev_tgt = priv_get(scope, csp_global, b"diting#g:nextSpvTarget")
            .unwrap_or_else(|| v8::undefined(scope).into());
        priv_set(scope, csp_global, b"diting#g:nextSpvTarget", this.into());
        STYLE_ATTR_CHECK_DEPTH.with(|c| c.set(c.get().saturating_add(1)));
        LAST_STYLE_ATTR_BLOCKED.with(|c| c.set(false));
        return Some(Some(CspSetAttrState {
            csp_global,
            prev_tgt,
            is_style: true,
        }));
    }
    let low_cow: std::borrow::Cow<'_, str> = if n_s.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(n_s.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(n_s)
    };
    let lk = v8_str(scope, &low_cow);
    if this.has(scope, lk.into()) != Some(true) {
        return Some(None);
    }
    let prev_tgt = priv_get(scope, csp_global, b"diting#g:nextSpvTarget")
        .unwrap_or_else(|| v8::undefined(scope).into());
    priv_set(scope, csp_global, b"diting#g:nextSpvTarget", this.into());

    if is_foreign_owner_doc(scope, csp_global, this) {
        if let Some(od) = crate::webidl::core::v8_util::owner_doc_get(scope, this.into())
            .and_then(as_obj)
            .or_else(|| prop_obj(scope, this, "ownerDocument"))
            .filter(|d| prop_obj(scope, *d, "_iframeEl").is_some())
        {
            let Some(val_v8) = val_arg.to_string(scope) else {
                priv_set(scope, csp_global, b"diting#g:nextSpvTarget", prev_tgt);
                return None;
            };
            let val_s = val_v8.to_rust_string_lossy(scope);
            let _ = crate::webidl::security::csp_report::check_iframe_script_attr_csp(
                scope,
                csp_global,
                od,
                Some(this),
                &val_s,
            );
        }
    } else if let Some(ops) = idx_obj(scope, state, IDX_OPS)
        && has_doc_csp(scope, ops)
    {
        let Some(val_v8) = val_arg.to_string(scope) else {
            priv_set(scope, csp_global, b"diting#g:nextSpvTarget", prev_tgt);
            return None;
        };
        IN_SET_ATTR_HANDLER_CHECK.with(|c| c.set(true));
        let _hg = SetAttrHandlerGuard;
        v8::tc_scope!(let tc, scope);
        let (kind_sa, empty) = (v8_str(tc, "script-attr"), v8_str(tc, ""));
        let ok = if let Some(chk) = priv_get_fn(tc, csp_global, b"diting#g:checkElementCsp") {
            chk.call(
                tc,
                csp_global.into(),
                &[kind_sa.into(), empty.into(), val_v8.into()],
            )
            .is_some_and(|v| v.boolean_value(tc))
        } else if let Some(op_chk) = prop_fn(tc, ops, "op_csp_check_element") {
            let r = op_chk
                .call(
                    tc,
                    ops.into(),
                    &[kind_sa.into(), empty.into(), val_v8.into()],
                )
                .is_some_and(|v| v.boolean_value(tc));
            flush_csp_for_el(tc, csp_global, &[this.into()]);
            r
        } else {
            true
        };
        if !ok && let Some(m) = idx_map(tc, state, IDX_CHECKED_HANDLER_SAMPLES) {
            let fv = v8::Boolean::new(tc, false);
            let _ = m.set(tc, val_v8.into(), fv.into());
        }
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }

    Some(Some(CspSetAttrState {
        csp_global,
        prev_tgt,
        is_style: false,
    }))
}

fn set_attr_csp_finish(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    state: CspSetAttrState<'_>,
    succeeded: bool,
) {
    let _sg = state.is_style.then_some(StyleAttrCheckGuard);
    if succeeded && state.is_style {
        set_prop_bool(scope, this, "_ditingStyleAttrChecked", true);
        if LAST_STYLE_ATTR_BLOCKED.with(|c| c.get()) {
            CSSOM_STYLE_DEPTH.with(|c| c.set(c.get().saturating_add(1)));
            let _cg = CssomStyleGuard;
            v8::tc_scope!(let tc, scope);
            crate::webidl::dom::domcore_elem_attr::clear_blocked_style_attr(
                tc,
                state.csp_global,
                this,
            );
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
        }
    }
    drop(_sg);
    priv_set(
        scope,
        state.csp_global,
        b"diting#g:nextSpvTarget",
        state.prev_tgt,
    );
}

// ============================================================================
// 3. Adopted/parser `[style]`, `<object>`/`<embed>`, `cloneNode`, `<link rel="prefetch">`
// ============================================================================

fn check_style_attr_on_el(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
    from_parser: bool,
) {
    let Some(ops) = idx_obj(scope, state, IDX_OPS) else {
        return;
    };
    if prop_bool(scope, el, "_ditingStyleAttrChecked")
        || !has_doc_csp(scope, ops)
        || is_foreign_owner_doc(scope, global, el)
    {
        return;
    }
    if from_parser {
        if let Some(ps) = priv_get_obj(scope, global, b"diting#g:parserStyledNids")
            && let Some(nid_v) = crate::dom_wrapper::dom_node_nid_opt(scope, el)
            && !set_contains_val(scope, ps, nid_v)
        {
            return;
        }
        if let Some(doc) = prop_obj(scope, global, "document")
            && prop_obj(scope, doc, "documentElement").is_some_and(|de| de.strict_equals(el.into()))
        {
            let mut mc = String::new();
            for m in qsa_objs(scope, doc, "meta[http-equiv]") {
                if elem_attr_str(scope, m, "http-equiv")
                    .trim()
                    .eq_ignore_ascii_case("content-security-policy")
                {
                    let c = elem_attr_str(scope, m, "content");
                    let ct = c.trim();
                    if !ct.is_empty() {
                        if !mc.is_empty() {
                            mc.push_str(", ");
                        }
                        mc.push_str(ct);
                    }
                }
            }
            let ser_csp = prop_fn(scope, ops, "op_csp_get_serialized")
                .and_then(|f| f.call(scope, ops.into(), &[]))
                .and_then(as_obj)
                .map(|obj| truthy_str(scope, obj, "csp").trim().to_string())
                .unwrap_or_default();
            if !mc.is_empty() && ser_csp == mc {
                set_prop_bool(scope, el, "_ditingStyleAttrChecked", true);
                return;
            }
        }
    }

    let sv_k = v8_str(scope, "style");
    let Some(sv_val) =
        call_method(scope, el, "getAttribute", &[sv_k.into()]).filter(|v| v.boolean_value(scope))
    else {
        return;
    };
    set_prop_bool(scope, el, "_ditingStyleAttrChecked", true);
    priv_set(scope, global, b"diting#g:nextSpvTarget", el.into());
    let mut ok = true;
    {
        v8::tc_scope!(let tc, scope);
        let (k_sa, emp) = (v8_str(tc, "style-attr"), v8_str(tc, ""));
        if let Some(res) = call_method(
            tc,
            ops,
            "op_csp_check_element",
            &[k_sa.into(), emp.into(), sv_val],
        ) {
            ok = res.boolean_value(tc);
        }
        flush_csp_for_el(tc, global, &[el.into()]);
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    priv_set(scope, global, b"diting#g:nextSpvTarget", undef);
    if !ok {
        CSSOM_STYLE_DEPTH.with(|c| c.set(c.get().saturating_add(1)));
        let _cg = CssomStyleGuard;
        v8::tc_scope!(let tc, scope);
        crate::webidl::dom::domcore_elem_attr::clear_blocked_style_attr(tc, global, el);
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
}

fn check_object_redirect_hops(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    abs_url: &str,
    parsed: Local<'_, v8::Object>,
) -> bool {
    let orig_tag = format!("__orig_url__{abs_url}");
    let mut hops: Vec<String> = Vec::new();
    if let Some(chain) = get_prop(scope, parsed, "redirect_chain").and_then(as_arr) {
        for i in 0..chain.length() {
            if let Some(s) = chain
                .get_index(scope, i)
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty() && s != abs_url)
                && !hops.contains(&s)
            {
                hops.push(s);
            }
        }
    }
    let fin = [
        truthy_str(scope, parsed, "final_url"),
        truthy_str(scope, parsed, "url"),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or_default();
    if (prop_bool(scope, parsed, "redirected") || !hops.is_empty())
        && !fin.is_empty()
        && fin != abs_url
        && !hops.contains(&fin)
    {
        hops.push(fin);
    }
    let mut allowed = true;
    for hop in hops {
        v8::tc_scope!(let tc, scope);
        if !op_check_el(tc, ops, "object:redirect", &hop, &orig_tag) {
            allowed = false;
        }
        flush_csp_for_el(tc, global, &[el.into()]);
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
    if !allowed {
        set_prop_bool(scope, el, "_ditingObjCspBlocked", true);
    }
    allowed
}

/// Enforce document `object-src` on `<object>` / `<embed>` initial URL and
/// redirect hops for a completed navigable fetch response, deduplicating
/// violation dispatch with `check_object_or_embed_el`. Returns `false` if
/// blocked by an enforced policy so callers refuse to commit the response.
pub(crate) fn check_object_or_embed_fetch_response(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    abs_url: &str,
    parsed: Option<Local<'_, v8::Object>>,
) -> bool {
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return true;
    };
    if !has_doc_csp(scope, ops) || is_foreign_owner_doc(scope, global, el) {
        return true;
    }
    if prop_bool(scope, el, "_ditingObjCspBlocked") {
        return false;
    }
    if prop_bool(scope, el, "_ditingObjCspRedirectChecked") {
        return true;
    }
    let already_init_checked = prop_bool(scope, el, "_ditingObjCspChecked");
    set_prop_bool(scope, el, "_ditingObjCspRedirectChecked", true);
    let mut allowed = true;
    if !already_init_checked && is_http_url(abs_url) {
        v8::tc_scope!(let tc, scope);
        if !op_check_el(tc, ops, "object", abs_url, "") {
            allowed = false;
            set_prop_bool(tc, el, "_ditingObjCspBlocked", true);
        }
        flush_csp_for_el(tc, global, &[el.into()]);
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
    if allowed && let Some(p) = parsed {
        allowed = check_object_redirect_hops(scope, global, ops, el, abs_url, p);
    }
    allowed
}

webidl_cb!(fn cb_obj_redirect_then(scope, global, args) -> Option<()> {
    let parsed = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0))?;
    let cfg = as_arr(args.data())?;
    let (Some(ops), Some(el)) = (idx_obj(scope, cfg, 0), idx_obj(scope, cfg, 1)) else {
        return None;
    };
    if prop_bool(scope, el, "_ditingObjCspRedirectChecked") {
        return None;
    }
    set_prop_bool(scope, el, "_ditingObjCspRedirectChecked", true);
    let abs_url = cfg
        .get_index(scope, 2)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let _ = check_object_redirect_hops(scope, global, ops, el, &abs_url, parsed);
});

fn check_object_or_embed_el(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if prop_bool(scope, el, "_ditingObjCspChecked")
        || !has_doc_csp(scope, ops)
        || is_foreign_owner_doc(scope, global, el)
    {
        return;
    }
    let tag = elem_tag_lower(scope, el);
    if tag != "object" && tag != "embed" {
        return;
    }
    set_prop_bool(scope, el, "_ditingObjCspChecked", true);
    let raw = elem_attr_str(scope, el, if tag == "object" { "data" } else { "src" });
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        v8::tc_scope!(let tc, scope);
        let _ = op_check_el(tc, ops, "object-no-url", "", "");
        flush_csp_for_el(tc, global, &[el.into()]);
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
        return;
    }
    let abs_url = resolve_url_str(trimmed, &doc_base_or_loc_href(scope, global));
    if !is_http_url(&abs_url) {
        return;
    }
    set_prop_bool(scope, el, "_ditingRtBooted", true);
    let ok = {
        v8::tc_scope!(let tc, scope);
        let r = op_check_el(tc, ops, "object", &abs_url, "");
        flush_csp_for_el(tc, global, &[el.into()]);
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
            true
        } else {
            r
        }
    };
    if !ok {
        set_prop_bool(scope, el, "_ditingObjCspBlocked", true);
        return;
    }
    let Some(orig_op) = priv_get_fn(scope, global, b"diting#g:origOpFetch") else {
        return;
    };
    let emp = v8_str(scope, "");
    let req = SimpleFetchReq {
        url: &abs_url,
        method: "GET",
        hdrs: "{\"__diting_csp_kind\":\"object\"}",
        mode: "no-cors",
    };
    let Some(p) = call_orig_fetch_simple(scope, global, orig_op, &req, emp.into())
        .and_then(|r| promise_resolve(scope, global, r))
        .and_then(as_obj)
    else {
        return;
    };
    let uv = v8_str(scope, &abs_url);
    let cfg = v8::Array::new(scope, 3);
    cfg.set_index(scope, 0, ops.into());
    cfg.set_index(scope, 1, el.into());
    cfg.set_index(scope, 2, uv.into());
    if let Some(then_cb) = mk_rt_fn(scope, cb_obj_redirect_then, cfg.into(), 1)
        && let Some(p2) = call_method(scope, p, "then", &[then_cb.into()]).and_then(as_obj)
    {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        if let Some(noop) = mk_rt_fn(scope, cb_noop, undef, 0) {
            let _ = call_method(scope, p2, "catch", &[noop.into()]);
        }
    }
}

fn scan_inserted_subtree_for_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    node: Local<'_, v8::Object>,
) {
    let Some(ops) = idx_obj(scope, state, IDX_OPS) else {
        return;
    };
    if !has_doc_csp(scope, ops) {
        return;
    }
    let nt = prop_i32(scope, node, "nodeType").unwrap_or(0);
    if nt != 1 && nt != 11 {
        return;
    }
    if nt == 1 {
        if is_foreign_owner_doc(scope, global, node) {
            return;
        }
        if prop_bool(scope, node, "_ditingClonedCssom") {
            set_prop_bool(scope, node, "_ditingStyleAttrChecked", true);
        } else if elem_has_attr(scope, node, "style") {
            check_style_attr_on_el(scope, global, state, node, false);
        }
        let tag = elem_tag_lower(scope, node);
        if tag == "object" || tag == "embed" {
            check_object_or_embed_el(scope, global, ops, node);
        } else if tag == "style" {
            crate::webidl::security::csp_report::check_shadow_style_el_csp(
                scope, global, ops, node,
            );
        }
    }
    if prop_fn(scope, node, "querySelectorAll").is_some() {
        for el in qsa_objs(scope, node, "[style]") {
            if !prop_bool(scope, el, "_ditingClonedCssom") {
                check_style_attr_on_el(scope, global, state, el, false);
            }
        }
        for el in qsa_objs(scope, node, "object, embed") {
            check_object_or_embed_el(scope, global, ops, el);
        }
        if nt == 11 && prop_obj(scope, node, "host").is_some() {
            let checked_m = idx_map(scope, state, IDX_CHECKED_HANDLER_SAMPLES);
            crate::webidl::security::csp_report::scan_shadow_root_csp(
                scope, global, ops, node, checked_m,
            );
        }
    }
}

webidl_cb!(fn cb_clone_node_wrap(scope, global, args, mut rv) -> Option<()> {
    let orig_clone = as_fn(args.data())?;
    let this = args.this();
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    let cloned_val = orig_clone.call(scope, this.into(), &fwd)?;
    {
        v8::tc_scope!(let tc, scope);
        if let Some(cloned) = as_obj(cloned_val).filter(|c| prop_i32(tc, *c, "nodeType") == Some(1))
        {
            let mark = prop_bool(tc, this, "_ditingStyleAttrChecked")
                || (prop_obj(tc, global, "document").is_some_and(|doc| {
                    get_prop(tc, this, "ownerDocument")
                        .is_some_and(|od| od.strict_equals(doc.into()))
                }) && priv_get_obj(
                    tc,
                    global,
                    b"diting#g:parserStyledNids",
                )
                .is_some_and(|ps| {
                    crate::dom_wrapper::dom_node_nid_opt(tc, this)
                        .is_some_and(|nid| !set_contains_val(tc, ps, nid))
                }));
            if mark {
                set_prop_bool(tc, cloned, "_ditingClonedCssom", true);
                set_prop_bool(tc, cloned, "_ditingStyleAttrChecked", true);
            }
            if args.get(0).boolean_value(tc) {
                crate::webidl::security::csp_report::copy_cloned_cssom_descendants(tc, global, this, cloned);
            }
        }
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
    rv.set(cloned_val);
});

webidl_cb!(fn cb_scan_inserted_subtree_for_csp(scope, global, args) {
    if let (Some(state), Some(node)) = (as_arr(args.data()), as_obj(args.get(0))) {
        scan_inserted_subtree_for_csp(scope, global, state, node);
    }
});

// ============================================================================
// 4. Parser CSP sweep (`__diting_sweepParserCsp` + `DOMContentLoaded`)
// ============================================================================

fn sweep_parser_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    ceiling: Option<f64>,
) {
    let Some(ops) = idx_obj(scope, state, IDX_OPS) else {
        return;
    };
    let Some(doc) = prop_obj(scope, global, "document") else {
        return;
    };
    if !has_doc_csp(scope, ops) || prop_fn(scope, doc, "querySelectorAll").is_none() {
        return;
    }
    let ceiling_val = ceiling.filter(|&c| c > 0.0);
    let past_ceiling = |s: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>| -> bool {
        ceiling_val.is_some_and(|ceil| {
            crate::dom_wrapper::dom_node_nid(s, el).is_some_and(|nid| (nid as f64) >= ceil)
        })
    };

    v8::tc_scope!(let tc, scope);
    if ceiling_val.is_some() {
        let orig_ai = idx_fn(tc, state, IDX_ORIG_ALLOWS_INLINE);
        let swept = idx_map(tc, state, IDX_SWEPT_STYLE_RESULTS);
        for st in qsa_objs(tc, doc, "style") {
            if prop_bool(tc, st, "_ditingStyleCspChecked") || past_ceiling(tc, st) {
                continue;
            }
            set_prop_bool(tc, st, "_ditingStyleCspChecked", true);
            let (txt, nonce) = (truthy_str(tc, st, "textContent"), nonce_of(tc, st));
            let ok = orig_ai.is_none_or(|f| {
                let (ks, nv, tv) = (v8_str(tc, "style"), v8_str(tc, &nonce), v8_str(tc, &txt));
                f.call(tc, ops.into(), &[ks.into(), nv.into(), tv.into()])
                    .is_some_and(|v| v.boolean_value(tc))
            });
            if !ok {
                set_prop_bool(tc, st, "_ditingCspBlockedStyle", true);
            }
            if let Some(sm) = swept {
                let tk = v8_str(tc, &txt);
                let q = sm
                    .get(tc, tk.into())
                    .and_then(as_arr)
                    .unwrap_or_else(|| v8::Array::new(tc, 0));
                let ql = q.length();
                q.set_index(tc, ql, v8::Boolean::new(tc, ok).into());
                let _ = sm.set(tc, tk.into(), q.into());
            }
            let z: Local<v8::Value> = v8::Integer::new(tc, 0).into();
            let (line_v, col_v) = priv_get_obj(tc, global, b"diting#g:parserStylePos")
                .and_then(|pm| {
                    let nid = crate::dom_wrapper::dom_node_nid(tc, st).filter(|&n| n != 0)?;
                    let nid_v: Local<v8::Value> = v8::Integer::new(tc, nid).into();
                    pm.get(tc, nid_v).and_then(as_obj)
                })
                .map(|pa| {
                    (
                        pa.get_index(tc, 0).unwrap_or(z),
                        pa.get_index(tc, 1).unwrap_or(z),
                    )
                })
                .unwrap_or((z, z));
            flush_csp_for_el(tc, global, &[st.into(), line_v, col_v]);
        }

        for el in qsa_objs(tc, doc, "*") {
            if past_ceiling(tc, el) || prop_bool(tc, el, "_ditingMarkupHandlerChecked") {
                continue;
            }
            let Some(attrs) = prop_obj(tc, el, "attributes") else {
                continue;
            };
            for j in 0..prop_u32(tc, attrs, "length").unwrap_or(0) {
                let Some(attr) = attrs.get_index(tc, j).and_then(as_obj) else {
                    continue;
                };
                let an = truthy_str(tc, attr, "name").to_ascii_lowercase();
                let an_v = v8_str(tc, &an);
                if an.len() > 2 && an.starts_with("on") && el.has(tc, an_v.into()) == Some(true) {
                    set_prop_bool(tc, el, "_ditingMarkupHandlerChecked", true);
                    let av = truthy_str(tc, attr, "value");
                    let _ = op_check_el(tc, ops, "script-attr", "", &av);
                    flush_csp_for_el(tc, global, &[el.into()]);
                }
            }
        }
    }

    for el in qsa_objs(tc, doc, "[style]") {
        if !past_ceiling(tc, el) {
            check_style_attr_on_el(tc, global, state, el, true);
        }
    }
    let _ = crate::webidl::dom::domhit_subres::boot_doc_css_resources(tc, global, doc, None);

    let checked_urls = idx_set(tc, state, IDX_CHECKED_STYLE_URLS);
    let base = doc_base_or_loc_href(tc, global);
    for lk in qsa_objs(tc, doc, "link[rel]") {
        if prop_bool(tc, lk, "_ditingLinkCspChecked") || past_ceiling(tc, lk) {
            continue;
        }
        if !elem_attr_str(tc, lk, "rel")
            .split_whitespace()
            .any(|t| t.eq_ignore_ascii_case("stylesheet"))
        {
            continue;
        }
        let href_raw = elem_attr_str(tc, lk, "href");
        let href = href_raw.trim();
        if href.is_empty() {
            continue;
        }
        set_prop_bool(tc, lk, "_ditingLinkCspChecked", true);
        let abs = resolve_url_str(href, &base);
        let abs_v = v8_str(tc, &abs);
        if let Some(cs) = checked_urls {
            if cs.has(tc, abs_v.into()).unwrap_or(false) {
                continue;
            }
            let _ = cs.add(tc, abs_v.into());
        }
        let nonce = nonce_of(tc, lk);
        let _ = op_check_el(tc, ops, "style", &abs, &nonce);
        flush_csp_for_el(tc, global, &[lk.into()]);
    }

    if ceiling_val.is_none() {
        for el in qsa_objs(tc, doc, "object, embed") {
            check_object_or_embed_el(tc, global, ops, el);
        }
    }
    crate::webidl::core::v8_util::tc_reset_safe!(tc);
}

webidl_cb!(fn cb_sweep_parser_csp(scope, global, args) {
    if let Some(state) = as_arr(args.data()) {
        let ceiling = args.get(0).is_number().then(|| args.get(0).number_value(scope)).flatten();
        sweep_parser_csp(scope, global, state, ceiling);
    }
});

webidl_cb!(pub(super) fn cb_dcl_sweep(scope, global, args) {
    let Some(cfg) = as_arr(args.data()) else {
        return;
    };
    if cfg.get_index(scope, 4).is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let Some(doc) = prop_obj(scope, global, "document") else {
        return;
    };
    // Ignore synthetic `DOMContentLoaded` dispatched directly on `window`
    // when registered on `window` in capture phase before `set_dom`.
    if as_obj(args.get(0))
        .and_then(|ev| get_prop(scope, ev, "target"))
        .is_some_and(|t| !t.strict_equals(doc.into()))
    {
        return;
    }
    cfg.set_index(scope, 4, v8::Boolean::new(scope, true).into());
    if let (Some(tgt), Some(rem_fn), Some(cb_v)) = (
        idx_obj(scope, cfg, 1),
        idx_fn(scope, cfg, 2),
        cfg.get_index(scope, 3),
    ) {
        v8::tc_scope!(let tc, scope);
        let ev_n = v8_str(tc, "DOMContentLoaded");
        let cap_v: Local<v8::Value> = v8::Boolean::new(tc, true).into();
        let _ = rem_fn.call(tc, tgt.into(), &[ev_n.into(), cb_v, cap_v]);
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
    cfg.set_index(scope, 3, v8::null(scope).into());
    if let Some(state) = cfg.get_index(scope, 0).and_then(as_arr) {
        sweep_parser_csp(scope, global, state, None);
    }
});

// ============================================================================
// Installer (pure native V8 — zero `v8::Script::compile`)
// ============================================================================

fn wrap_obj_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'_, v8::Object>,
    name: &str,
    flag: &str,
    cb: RawCb,
    arity: i32,
    data: Local<'s, v8::Value>,
) {
    if let Some(w) = make_native_fn(scope, cb, name, arity, Some(data)) {
        set_prop_bool(scope, w.into(), flag, true);
        v8::tc_scope!(let tc, scope);
        set_prop(tc, target, name, w.into());
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
}

pub(super) fn install_extra_csp_dom_hooks<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'s, v8::Object>,
) {
    if prop_bool(scope, global, "__ditingExtraCspDomHooked") {
        return;
    }
    def_hidden_ro(
        scope,
        global,
        "__ditingExtraCspDomHooked",
        v8::Boolean::new(scope, true).into(),
    );

    let state = v8::Array::new(scope, 5);
    let (swept_map, checked_urls, checked_handlers) = (
        v8::Map::new(scope),
        v8::Set::new(scope),
        v8::Map::new(scope),
    );
    let null_v: Local<v8::Value> = v8::null(scope).into();
    state.set_index(scope, IDX_OPS, ops.into());
    state.set_index(scope, IDX_ORIG_ALLOWS_INLINE, null_v);
    state.set_index(scope, IDX_SWEPT_STYLE_RESULTS, swept_map.into());
    state.set_index(scope, IDX_CHECKED_STYLE_URLS, checked_urls.into());
    state.set_index(scope, IDX_CHECKED_HANDLER_SAMPLES, checked_handlers.into());
    set_priv(scope, global, PRIV_DOM_HOOK_STATE, state.into());

    priv_set_bool(scope, global, b"diting#g:cspMetaHookInstalled", true);

    if let Some(orig) = prop_fn(scope, global, "_elementSheet")
        .filter(|f| !prop_bool(scope, (*f).into(), "__ditingCspWrapped"))
    {
        wrap_obj_fn(
            scope,
            global,
            "_elementSheet",
            "__ditingCspWrapped",
            cb_element_sheet_wrap,
            1,
            orig.into(),
        );
    }
    if let Some(orig) = prop_fn(scope, ops, "op_csp_allows_inline")
        .filter(|f| !prop_bool(scope, (*f).into(), "__ditingCspWrapped"))
    {
        state.set_index(scope, IDX_ORIG_ALLOWS_INLINE, orig.into());
        wrap_obj_fn(
            scope,
            ops,
            "op_csp_allows_inline",
            "__ditingCspWrapped",
            cb_allows_inline_wrap,
            3,
            state.into(),
        );
    }
    if let Some(orig) = prop_fn(scope, ops, "op_csp_allows_url")
        .filter(|f| !prop_bool(scope, (*f).into(), "__ditingCspWrapped"))
    {
        let cfg = v8::Array::new(scope, 3);
        cfg.set_index(scope, 0, ops.into());
        cfg.set_index(scope, 1, orig.into());
        cfg.set_index(scope, 2, checked_urls.into());
        wrap_obj_fn(
            scope,
            ops,
            "op_csp_allows_url",
            "__ditingCspWrapped",
            cb_allows_url_wrap,
            3,
            cfg.into(),
        );
    }

    if let Some(css_proto) = prop_obj(scope, global, "CSSStyleDeclaration")
        .and_then(|c| prop_obj(scope, c, "prototype"))
        .filter(|p| !prop_bool(scope, *p, "__ditingCspCssomWrapped"))
    {
        def_hidden_ro(
            scope,
            css_proto,
            "__ditingCspCssomWrapped",
            v8::Boolean::new(scope, true).into(),
        );
        if let Some(h) = obj_helpers(scope, global) {
            let ct_name: Local<Name> = v8_str(scope, "cssText").into();
            if let Some(desc) = get_own_desc(scope, &h, css_proto, ct_name)
                && let Some(orig_set) = prop_fn(scope, desc, "set")
                && let Some(new_set) = make_native_fn(
                    scope,
                    cb_cssom_css_text_set,
                    "set cssText",
                    1,
                    Some(orig_set.into()),
                )
            {
                let orig_get = prop_fn(scope, desc, "get");
                let enum_b = prop_bool(scope, desc, "enumerable");
                let conf_b = prop_bool(scope, desc, "configurable");
                define_accessor(
                    scope,
                    &h,
                    css_proto,
                    ct_name,
                    orig_get,
                    Some(new_set),
                    enum_b,
                    conf_b,
                );
            }
        }
        for m in ["setProperty", "removeProperty"] {
            if let Some(om) = prop_fn(scope, css_proto, m)
                && let Some(wm) = make_native_fn(scope, cb_cssom_method_wrap, m, 0, Some(om.into()))
            {
                set_prop(scope, css_proto, m, wm.into());
            }
        }
    }

    if let Some(orig) = prop_fn(scope, ops, "op_csp_check_element")
        .filter(|f| !prop_bool(scope, (*f).into(), "__ditingCspWrapped"))
    {
        let cfg = v8::Array::new(scope, 3);
        cfg.set_index(scope, 0, ops.into());
        cfg.set_index(scope, 1, orig.into());
        cfg.set_index(scope, 2, checked_handlers.into());
        wrap_obj_fn(
            scope,
            ops,
            "op_csp_check_element",
            "__ditingCspWrapped",
            cb_check_element_wrap,
            3,
            cfg.into(),
        );
    }
    // Register folded CSP `style`/`on*` hooks directly into native
    // `domcore_elem_attr::set_element_attr_impl` so `FAST_EL_SET_ATTR` stays
    // intact and zero V8 wrapper overhead runs on ordinary attributes.
    crate::webidl::dom::domcore_elem_attr::register_csp_set_attr_hooks(
        is_cssom_style_depth_active,
        set_attr_csp_before,
        set_attr_csp_finish,
    );
    if let Some(node_proto) =
        prop_obj(scope, global, "Node").and_then(|c| prop_obj(scope, c, "prototype"))
        && let Some(orig) = prop_fn(scope, node_proto, "cloneNode")
            .filter(|f| !prop_bool(scope, (*f).into(), "__ditingCspCloneWrapped"))
    {
        wrap_obj_fn(
            scope,
            node_proto,
            "cloneNode",
            "__ditingCspCloneWrapped",
            cb_clone_node_wrap,
            1,
            orig.into(),
        );
    }

    if let Some(f) = make_native_fn(
        scope,
        cb_scan_prefetch_subtree,
        "scanPrefetchSubtree",
        1,
        Some(ops.into()),
    ) {
        priv_set(scope, global, b"diting#g:scanPrefetchSubtree", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_scan_inserted_subtree_for_csp,
        "scanInsertedSubtreeForCsp",
        1,
        Some(state.into()),
    ) {
        priv_set(
            scope,
            global,
            b"diting#g:scanInsertedSubtreeForCsp",
            f.into(),
        );
    }
    if let Some(orig) = prop_fn(scope, ops, "op_fetch_url_sync")
        .filter(|f| !prop_bool(scope, (*f).into(), "__ditingCspWrapped"))
    {
        let cfg = v8::Array::new(scope, 2);
        cfg.set_index(scope, 0, ops.into());
        cfg.set_index(scope, 1, orig.into());
        wrap_obj_fn(
            scope,
            ops,
            "op_fetch_url_sync",
            "__ditingCspWrapped",
            cb_op_fetch_url_sync_wrap,
            1,
            cfg.into(),
        );
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_sweep_parser_csp,
        "sweepParserCsp",
        1,
        Some(state.into()),
    ) {
        priv_set(scope, global, b"diting#g:sweepParserCsp", f.into());
    }
    super::ensure_dcl_csp_sweep_hooked(scope, global);
}

// ============================================================================
// Per-iframe SPV network reporting helpers
// ============================================================================

pub(super) fn num_or_default<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
    default: i32,
) -> Local<'s, v8::Value> {
    get_prop(scope, obj, key)
        .filter(|v| v.is_number())
        .unwrap_or_else(|| v8::Integer::new(scope, default).into())
}

pub(super) fn copy_str_fields(
    scope: &mut v8::PinScope<'_, '_>,
    src: Local<'_, v8::Object>,
    dst: Local<'_, v8::Object>,
    pairs: &[(&str, &str)],
) {
    for &(dst_k, src_k) in pairs {
        let val = truthy_str(scope, src, src_k);
        set_prop_str(scope, dst, dst_k, &val);
    }
}

fn strip_blob_prefix(s: &str) -> &str {
    if s.len() >= 5 && s.as_bytes()[..5].eq_ignore_ascii_case(b"blob:") {
        &s[5..]
    } else {
        s
    }
}

pub(super) fn send_iframe_net_report(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc_opt: Option<Local<'_, v8::Object>>,
    win_opt: Option<Local<'_, v8::Object>>,
    v: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    if prop_bool(tc, v, "_netReported") {
        return;
    }
    set_prop_bool(tc, v, "_netReported", true);
    let ic = doc_opt
        .and_then(|d| prop_obj(tc, d, "__diting_iframeCsp"))
        .or_else(|| win_opt.and_then(|w| prop_obj(tc, w, "__diting_iframeCsp")));
    let raw_full = ic
        .map(|c| truthy_str(tc, c, "docUrl"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| truthy_str(tc, v, "documentURI"));
    let raw_base = strip_blob_prefix(&raw_full);
    let base = if is_http_url(raw_base) {
        raw_base.to_string()
    } else {
        let loc = prop_obj(tc, global, "location")
            .map(|l| truthy_str(tc, l, "href"))
            .unwrap_or_default();
        strip_blob_prefix(&loc).to_string()
    };
    let disp = truthy_str(tc, v, "disposition");
    let disp_s = if disp.is_empty() { "enforce" } else { &disp };

    let (report_to, ic_ep) = (
        truthy_str(tc, v, "reportTo"),
        ic.map(|c| truthy_str(tc, c, "ep")).unwrap_or_default(),
    );
    if !report_to.is_empty()
        && !ic_ep.is_empty()
        && let Some(ep_url) = parse_reporting_endpoints(&ic_ep, &base).get(&report_to)
    {
        let ua = prop_obj(tc, global, "navigator")
            .map(|n| truthy_str(tc, n, "userAgent"))
            .unwrap_or_default();
        let doc_uri = truthy_str(tc, v, "documentURI");
        let body = v8::Object::new(tc);
        copy_str_fields(
            tc,
            v,
            body,
            &[
                ("documentURL", "documentURI"),
                ("referrer", "referrer"),
                ("blockedURL", "blockedURI"),
                ("effectiveDirective", "effectiveDirective"),
                ("originalPolicy", "originalPolicy"),
                ("sourceFile", "sourceFile"),
                ("sample", "sample"),
            ],
        );
        set_prop_str(tc, body, "disposition", disp_s);
        for (k, def) in [("statusCode", 200), ("lineNumber", 0), ("columnNumber", 0)] {
            let nv = num_or_default(tc, v, k, def);
            set_prop(tc, body, k, nv);
        }
        let entry = v8::Object::new(tc);
        set_prop_i32(tc, entry, "age", 0);
        set_prop_str(tc, entry, "type", "csp-violation");
        set_prop_str(
            tc,
            entry,
            "url",
            if !doc_uri.is_empty() { &doc_uri } else { &base },
        );
        set_prop_str(tc, entry, "user_agent", &ua);
        set_prop(tc, entry, "body", body.into());
        let arr = v8::Array::new(tc, 1);
        arr.set_index(tc, 0, entry.into());
        post_json_report(tc, global, ep_url, arr.into());
        return;
    }

    if let Some(uris) = prop_arr(tc, v, "reportUris").filter(|a| a.length() > 0 && !base.is_empty())
    {
        let inner = v8::Object::new(tc);
        copy_str_fields(
            tc,
            v,
            inner,
            &[
                ("document-uri", "documentURI"),
                ("referrer", "referrer"),
                ("violated-directive", "violatedDirective"),
                ("effective-directive", "effectiveDirective"),
                ("original-policy", "originalPolicy"),
                ("blocked-uri", "blockedURI"),
                ("script-sample", "sample"),
            ],
        );
        set_prop_str(tc, inner, "disposition", disp_s);
        let sc = num_or_default(tc, v, "statusCode", 200);
        set_prop(tc, inner, "status-code", sc);
        for (dk, sk) in [("url-hash", "urlHash"), ("eval-hash", "evalHash")] {
            if let Some(hv) = get_prop(tc, v, sk).filter(|x| x.boolean_value(tc)) {
                set_prop(tc, inner, dk, hv);
            }
        }
        let wrap = v8::Object::new(tc);
        set_prop(tc, wrap, "csp-report", inner.into());
        if let (Some(payload), Some(orig_op)) = (
            v8::json::stringify(tc, wrap.into()),
            priv_get_fn(tc, global, b"diting#g:origOpFetch"),
        ) {
            for i in 0..uris.length() {
                let Some(raw_uri) = uris.get_index(tc, i).and_then(|x| x.to_string(tc)) else {
                    continue;
                };
                let u = resolve_url_str(&raw_uri.to_rust_string_lossy(tc), &base);
                if is_http_url(&u) {
                    v8::tc_scope!(let itc, tc);
                    let req = SimpleFetchReq {
                        url: &u,
                        method: "POST",
                        hdrs: r#"{"Content-Type":"application/csp-report"}"#,
                        mode: "no-cors",
                    };
                    if let Some(p) =
                        call_orig_fetch_simple(itc, global, orig_op, &req, payload.into())
                            .and_then(as_obj)
                    {
                        let undef: Local<v8::Value> = v8::undefined(itc).into();
                        if let Some(noop) = mk_rt_fn(itc, cb_noop, undef, 0) {
                            let _ = call_method(itc, p, "catch", &[noop.into()]);
                        }
                    }
                    crate::webidl::core::v8_util::tc_reset_safe!(itc);
                }
            }
        }
    }
    crate::webidl::core::v8_util::tc_reset_safe!(tc);
}
