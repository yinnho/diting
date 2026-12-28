//! Frame tree, origin (including opaque-origin identity tokens),
//! Permissions-Policy (`allow="tools ..."`), and document liveness helpers
//! for WebMCP (`webmcp_api.rs` / `webmcp_core.rs` / `webmcp_forms.rs`).

use super::{
    FLAG_UNLOADED, Obj, PRIV_OPAQUE_ORIGIN_ID, ST_FLAGS, Scope, flag_has, get_attr, state_of_doc,
};
use crate::webidl::core::dispatch::unwrap_platform_proxy;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, get_priv_val, idx_obj, prop_bool, prop_obj, set_priv_val,
};
use crate::webidl::fetch::blob_form::get_prop;
use v8::Local;

static NEXT_OPAQUE_ORIGIN_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(super) fn frame_el_of<'s>(s: &mut Scope<'s, '_>, doc: Obj<'_>) -> Option<Obj<'s>> {
    v8::tc_scope!(let tc, s);
    let res = prop_obj(tc, doc, "_iframeEl").or_else(|| {
        let w = prop_obj(tc, doc, "defaultView")?;
        crate::webidl::iframe::iframe_nav::frame_el_of_win(tc, w)
    });
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    res
}

pub(super) fn window_origin_str(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    doc_opt: Option<Obj<'_>>,
) -> Option<String> {
    v8::tc_scope!(let tc, s);
    let g_loc = Local::new(tc, g);
    let w = doc_opt
        .and_then(|d| frame_el_of(tc, d))
        .and_then(|f| prop_obj(tc, f, "_iframeWin"))
        .or_else(|| doc_opt.and_then(|d| prop_obj(tc, d, "defaultView")))
        .unwrap_or(g_loc);
    let out = get_prop(tc, w, "origin")
        .and_then(|v| v.to_string(tc))
        .map(|st| st.to_rust_string_lossy(tc));
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    out
}

pub(super) fn origin_of_opt(s: &mut Scope<'_, '_>, g: Obj<'_>, doc_opt: Option<Obj<'_>>) -> String {
    if window_origin_str(s, g, doc_opt).as_deref() == Some("null") {
        return "null".to_string();
    }
    if let Some(doc) = doc_opt {
        v8::tc_scope!(let tc, s);
        let url_orig = get_prop(tc, doc, "URL")
            .and_then(|v| v.to_string(tc))
            .map(|st| st.to_rust_string_lossy(tc))
            .filter(|u| {
                (u.len() >= 5 && u.as_bytes()[..5].eq_ignore_ascii_case(b"http:"))
                    || (u.len() >= 6 && u.as_bytes()[..6].eq_ignore_ascii_case(b"https:"))
            })
            .and_then(|u| url::Url::parse(&u).ok())
            .map(|p| p.origin().ascii_serialization());
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        } else if let Some(o) = url_orig {
            return o;
        }
    }
    window_origin_str(s, g, doc_opt).unwrap_or_else(|| "null".to_string())
}

pub(super) fn origin_of(s: &mut Scope<'_, '_>, g: Obj<'_>, doc: Obj<'_>) -> String {
    origin_of_opt(s, g, Some(doc))
}

fn opaque_origin_token_depth(s: &mut Scope<'_, '_>, g: Obj<'_>, doc: Obj<'_>, depth: u8) -> u64 {
    let raw = unwrap_platform_proxy(s, doc).unwrap_or_else(|| Local::new(s, doc));
    if let Some(v) = get_priv_val(s, raw, PRIV_OPAQUE_ORIGIN_ID).and_then(|v| v.number_value(s))
        && v >= 1.0
    {
        return v as u64;
    }
    let inherited = if depth < 16 {
        if let Some(fe) = frame_el_of(s, doc) {
            if prop_bool(s, fe, "_isAuxPopup") {
                // `about:blank` auxiliary popup copies its opener's opaque origin.
                prop_obj(s, fe, "_parentWin")
                    .and_then(|pw| prop_obj(s, pw, "document").or_else(|| prop_obj(s, pw, "_doc")))
                    .filter(|od| !od.strict_equals(doc.into()) && origin_of(s, g, *od) == "null")
                    .map(|od| opaque_origin_token_depth(s, g, od, depth + 1))
            } else if crate::webidl::iframe::iframe_nav::is_sandboxed_opaque(s, fe) {
                None
            } else {
                let is_data = get_prop(s, doc, "_url")
                    .or_else(|| get_prop(s, doc, "URL"))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(s))
                    .is_some_and(|u| {
                        u.as_bytes()
                            .get(..5)
                            .is_some_and(|p| p.eq_ignore_ascii_case(b"data:"))
                    });
                if is_data {
                    None
                } else {
                    // Copy parent's opaque origin ONLY when parent does NOT carry an
                    // active sandboxed-origin flag (e.g., an unsandboxed child iframe
                    // inside a popup that escaped sandbox via allow-popups-to-escape-sandbox).
                    // An unsandboxed `<iframe srcdoc>` inside a CSP-sandboxed document
                    // inherits the sandboxed-origin flag and mints a distinct opaque origin.
                    let parent_doc = prop_obj(s, fe, "ownerDocument");
                    let parent_escaped_popup = parent_doc
                        .and_then(|pd| frame_el_of(s, pd))
                        .is_some_and(|pfe| {
                            prop_bool(s, pfe, "_isAuxPopup")
                                && !crate::webidl::iframe::iframe_nav::is_sandboxed_opaque(s, pfe)
                        });
                    if parent_escaped_popup {
                        parent_doc
                            .filter(|pd| !pd.strict_equals(doc.into()))
                            .map(|pd| opaque_origin_token_depth(s, g, pd, depth + 1))
                    } else {
                        None
                    }
                }
            }
        } else {
            None
        }
    } else {
        None
    };
    let tok = inherited.unwrap_or_else(|| {
        NEXT_OPAQUE_ORIGIN_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    });
    set_priv_val(
        s,
        raw,
        PRIV_OPAQUE_ORIGIN_ID,
        v8::Number::new(s, tok as f64).into(),
    );
    tok
}

pub(super) fn same_origin_docs(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    doc_a: Obj<'_>,
    doc_b: Obj<'_>,
) -> bool {
    if doc_a.strict_equals(doc_b.into()) {
        return true;
    }
    let oa = origin_of(s, g, doc_a);
    let ob = origin_of(s, g, doc_b);
    if oa != ob {
        return false;
    }
    if oa != "null" {
        return true;
    }
    opaque_origin_token_depth(s, g, doc_a, 0) == opaque_origin_token_depth(s, g, doc_b, 0)
}

fn policy_ok_inner(s: &mut Scope<'_, '_>, g: Obj<'_>, doc: Obj<'_>, depth: u8) -> bool {
    let Some(fe) = frame_el_of(s, doc) else {
        return true;
    };
    if prop_bool(s, fe, "_isAuxPopup") {
        return true;
    }
    let parent = prop_obj(s, fe, "ownerDocument");
    if !policy_ok_depth(s, g, parent, depth + 1) {
        return false;
    }
    let me = origin_of(s, g, doc);
    let allow = get_attr(s, fe, "allow").unwrap_or_default();
    for part in allow.split(';') {
        let tokens: Vec<&str> = part.split_whitespace().collect();
        if !tokens.first().is_some_and(|t| {
            t.eq_ignore_ascii_case("tools") || t.eq_ignore_ascii_case("tool-composition")
        }) {
            continue;
        }
        if tokens.len() == 1 {
            return true;
        }
        return tokens[1..].iter().any(|&tok| {
            tok == "*"
                || tok.eq_ignore_ascii_case("'src'")
                || (tok.eq_ignore_ascii_case("'self'") && origin_of_opt(s, g, parent) == me)
                || tok.strip_suffix('/').unwrap_or(tok) == me
        });
    }
    true
}

fn policy_ok_depth(s: &mut Scope<'_, '_>, g: Obj<'_>, doc_opt: Option<Obj<'_>>, depth: u8) -> bool {
    if depth > 32 {
        return false;
    }
    let Some(doc) = doc_opt else {
        return true;
    };
    v8::tc_scope!(let tc, s);
    let res = policy_ok_inner(tc, g, doc, depth);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return false;
    }
    res
}

pub(super) fn policy_ok(s: &mut Scope<'_, '_>, g: Obj<'_>, doc: Obj<'_>) -> bool {
    policy_ok_depth(s, g, Some(doc), 0)
}

fn top_of_inner<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, doc: Obj<'_>) -> Option<Obj<'s>> {
    let g_loc = Local::new(s, g);
    if let Some(fe) = frame_el_of(s, doc) {
        if prop_bool(s, fe, "_isAuxPopup") {
            return prop_obj(s, fe, "_auxPopupReturn").or_else(|| prop_obj(s, fe, "_iframeWin"));
        }
        let mut cur = prop_obj(s, fe, "ownerDocument");
        for _ in 0..64 {
            let c = cur?;
            if let Some(pfe) = frame_el_of(s, c) {
                if prop_bool(s, pfe, "_isAuxPopup") {
                    return prop_obj(s, pfe, "_auxPopupReturn")
                        .or_else(|| prop_obj(s, pfe, "_iframeWin"));
                }
                cur = prop_obj(s, pfe, "ownerDocument");
            } else {
                let dv = prop_obj(s, c, "defaultView").unwrap_or(g_loc);
                return prop_obj(s, dv, "top")
                    .or_else(|| prop_obj(s, c, "defaultView"))
                    .or(Some(g_loc));
            }
        }
    }
    let dv = prop_obj(s, doc, "defaultView").unwrap_or(g_loc);
    prop_obj(s, dv, "top")
}

pub(super) fn top_of<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, doc: Obj<'_>) -> Option<Obj<'s>> {
    v8::tc_scope!(let tc, s);
    let res = top_of_inner(tc, g, doc);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    res
}

pub(super) fn active(s: &mut Scope<'_, '_>, doc: Obj<'_>) -> bool {
    v8::tc_scope!(let tc, s);
    let res = if state_of_doc(tc, doc).is_some_and(|st| flag_has(tc, st, ST_FLAGS, FLAG_UNLOADED)) {
        false
    } else if let Some(fe) = frame_el_of(tc, doc) {
        let live_container = if prop_bool(tc, fe, "_isAuxPopup") {
            !prop_obj(tc, fe, "_iframeWin").is_some_and(|w| prop_bool(tc, w, "closed"))
        } else {
            !get_prop(tc, fe, "isConnected").is_some_and(|v| v.is_false())
        };
        live_container
            && !get_prop(tc, fe, "_iframeDoc")
                .is_some_and(|id| id.boolean_value(tc) && !id.strict_equals(doc.into()))
    } else {
        prop_obj(tc, doc, "defaultView").is_some_and(|w| !prop_bool(tc, w, "closed"))
    };
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return false;
    }
    res
}

pub(super) fn same_tree(s: &mut Scope<'_, '_>, g: Obj<'_>, a: Obj<'_>, b: Obj<'_>) -> bool {
    let (Some(ta), Some(tb)) = (top_of(s, g, a), top_of(s, g, b)) else {
        return false;
    };
    ta.strict_equals(tb.into())
}

fn frame_id_inner(s: &mut Scope<'_, '_>, g: Obj<'_>, doc: Obj<'_>) -> Option<String> {
    let Some(w) = prop_obj(s, doc, "defaultView") else {
        return Some(String::new());
    };
    if get_prop(s, w, "top").is_some_and(|t| t.strict_equals(w.into())) {
        return Some(String::new());
    }
    let list_fn = crate::webidl::core::v8_util::priv_get_fn(s, g, b"diting#g:listFrames")?;
    let find_fn = crate::webidl::core::v8_util::priv_get_fn(s, g, b"diting#g:findIframeById")?;
    let list = as_arr(list_fn.call(s, g.into(), &[])?)?;
    for i in 0..list.length() {
        let Some(fid_v) = idx_obj(s, list, i).and_then(|f| get_prop(s, f, "frameId")) else {
            continue;
        };
        let Some(el) = find_fn.call(s, g.into(), &[fid_v]).and_then(as_obj) else {
            continue;
        };
        let ew = prop_obj(s, el, "_iframeWin").or_else(|| prop_obj(s, el, "contentWindow"));
        if ew.is_some_and(|x| x.strict_equals(w.into())) {
            return Some(fid_v.to_rust_string_lossy(s));
        }
    }
    None
}

pub(super) fn frame_id_of(s: &mut Scope<'_, '_>, g: Obj<'_>, doc: Obj<'_>) -> Option<String> {
    v8::tc_scope!(let tc, s);
    let res = frame_id_inner(tc, g, doc);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    res
}
