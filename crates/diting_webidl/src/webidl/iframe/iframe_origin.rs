//! HTML §7.5 origin / same-origin-domain / cross-origin-isolated checks for `<iframe>`.
//! Split partner of `iframe_nav.rs`.

use super::iframe_nav::{
    active_incumbent_window, el_attr_native, frame_el_of_win, is_sandboxed_opaque, page_origin,
    parse_origin_rust, url_inherits_parent_origin, window_origin,
};
use super::iframe_proxy::frame_window_face_for;
use crate::webidl::core::convert::new_dom_exception;
use crate::webidl::core::v8_util::{as_obj, idx_obj, prop_arr, prop_bool, prop_obj, prop_str};
use crate::webidl::core::value_families::call_method;
use crate::webidl::fetch::blob_form::{get_prop, v8_str};
use v8::Local;

pub(crate) fn parent_frame_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    prop_obj(scope, el, "ownerDocument").and_then(|d| prop_obj(scope, d, "_iframeEl"))
}

#[rustfmt::skip]
pub(crate) fn is_xo_allowed(prop: &str) -> bool {
    matches!(
        prop,
        "postMessage" | "closed" | "frames" | "length" | "location" | "opener" | "parent"
        | "self" | "top" | "window" | "blur" | "close" | "focus" | "then"
    )
}

pub(crate) use crate::webidl::core::v8_util::is_ascii_digits;

pub(crate) fn throw_xo_sec_err(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let inc = active_incumbent_window(scope, global);
    let po = window_origin(scope, global, inc, "null");
    let msg = format!("Blocked a frame with origin \"{po}\" from accessing a cross-origin frame.");
    let caller_ctx = super::iframe_xo_wrap::xo_caller_context(scope, global);
    let cscope = &mut v8::ContextScope::new(scope, caller_ctx);
    let exc = new_dom_exception(cscope, &msg, "SecurityError");
    cscope.throw_exception(exc);
}

pub(crate) fn is_same_origin_with_host(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    is_same_origin_with_host_depth(scope, global, el, 0)
}

fn is_same_origin_with_host_depth(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    depth: u8,
) -> bool {
    if is_sandboxed_opaque(scope, el) {
        return false;
    }
    let committed_doc_url = prop_obj(scope, el, "_iframeDoc")
        .and_then(|d| get_prop(scope, d, "_url"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope));
    let has_committed_doc = committed_doc_url.is_some();
    let frame_url = committed_doc_url
        .or_else(|| {
            get_prop(scope, el, "src")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_default();
    let inherits_parent_origin = if has_committed_doc {
        url_inherits_parent_origin(&frame_url)
    } else {
        el_attr_native(scope, el, "srcdoc").is_some() || url_inherits_parent_origin(&frame_url)
    };
    if inherits_parent_origin {
        if depth < 16
            && let Some(pfe) = parent_frame_el(scope, el)
            && !pfe.strict_equals(el.into())
        {
            return is_same_origin_with_host_depth(scope, global, pfe, depth + 1);
        }
        return true;
    }
    let host_origin = page_origin(scope, global, "");
    if host_origin.is_empty() || host_origin == "null" {
        return false;
    }
    let Some(fo) = parse_origin_rust(&frame_url) else {
        return false;
    };
    fo != "null" && host_origin == fo
}

/// Resolve the effective `(domain_set, domain_override)` of `doc`, following
/// HTML §7.5.2 origin aliasing for `about:blank` / `about:srcdoc` / `javascript:`
/// child documents that inherit their creator's origin tuple (including `domain`).
fn effective_doc_domain_override(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> Option<String> {
    let mut cur = Local::new(scope, doc);
    for _ in 0..16 {
        if prop_bool(scope, cur, "_domainSet") {
            return prop_str(scope, cur, "_domainOverride").filter(|s| !s.is_empty());
        }
        let fe = prop_obj(scope, cur, "_iframeEl")?;
        if is_sandboxed_opaque(scope, fe) {
            return None;
        }
        let doc_url = prop_str(scope, cur, "_url").unwrap_or_default();
        if !url_inherits_parent_origin(&doc_url) {
            return None;
        }
        let parent_doc = parent_frame_el(scope, fe)
            .and_then(|pfe| prop_obj(scope, pfe, "_iframeDoc"))
            .or_else(|| prop_obj(scope, global, "document"))?;
        if parent_doc.strict_equals(cur.into()) {
            return None;
        }
        cur = parent_doc;
    }
    None
}

/// HTML §7.5.2: an initial `about:blank` / `about:srcdoc` / `javascript:`
/// iframe document inherits its creator document's origin tuple, including any
/// relaxed `document.domain`. Without copying `_domainSet`/`_domainOverride`
/// onto the child doc, a parent that already set `document.domain` (common on
/// `detail.tmall.com` / `s.taobao.com`) gets blocked with a `SecurityError`
/// when accessing its own newly created `about:blank` iframe.
pub(crate) fn inherit_creator_domain(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    iframe_el: Local<'_, v8::Value>,
    doc_url: &str,
) {
    let Some(el) = as_obj(iframe_el) else {
        return;
    };
    if is_sandboxed_opaque(scope, el) {
        return;
    }
    if !url_inherits_parent_origin(doc_url) && el_attr_native(scope, el, "srcdoc").is_none() {
        return;
    }
    let Some(creator_doc) = parent_frame_el(scope, el)
        .and_then(|pfe| prop_obj(scope, pfe, "_iframeDoc"))
        .or_else(|| prop_obj(scope, global, "document"))
    else {
        return;
    };
    if let Some(dom) = effective_doc_domain_override(scope, global, creator_doc) {
        let norm_v = v8_str(scope, &dom);
        super::iframe_doc::def_own_val(scope, global, doc, "_domainOverride", norm_v.into());
        let tv = v8::Boolean::new(scope, true);
        super::iframe_doc::def_own_val(scope, global, doc, "_domainSet", tv.into());
        super::iframe_context::mark_iframe_domain_set(scope);
    }
}

/// Resolve the inherited `document.domain` string for an `about:blank` /
/// `about:srcdoc` child document from its immediate parent document.
pub(crate) fn inherited_parent_domain(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> String {
    let parent_doc = prop_obj(scope, doc, "_iframeEl")
        .and_then(|el| parent_frame_el(scope, el))
        .and_then(|pfe| prop_obj(scope, pfe, "_iframeDoc"))
        .or_else(|| prop_obj(scope, global, "document"));
    parent_doc
        .and_then(|d| get_prop(scope, d, "domain"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

/// HTML §7.5 "same origin-domain" check: true when both `win_a` and `win_b`
/// explicitly relaxed `document.domain` to the same effective domain (or
/// alias a creator document that did via `about:blank`/`about:srcdoc`) and
/// share a non-opaque URL scheme.
pub(crate) fn is_same_origin_domain_windows(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win_a: Option<Local<'_, v8::Object>>,
    win_b: Option<Local<'_, v8::Object>>,
) -> bool {
    let doc_of = |sc: &mut v8::PinScope<'_, '_>,
                  w: Option<Local<'_, v8::Object>>|
     -> Option<(String, String)> {
        let wo = w.unwrap_or(global);
        let doc = if wo.strict_equals(global.into()) {
            prop_obj(sc, global, "document")?
        } else {
            prop_obj(sc, wo, "_doc")
                .or_else(|| frame_el_of_win(sc, wo).and_then(|fe| prop_obj(sc, fe, "_iframeDoc")))?
        };
        let dom = effective_doc_domain_override(sc, global, doc)?;
        let orig = window_origin(sc, global, Some(wo), "");
        if orig.is_empty() || orig == "null" {
            return None;
        }
        let scheme = orig.split("://").next().unwrap_or("").to_ascii_lowercase();
        if scheme.is_empty() {
            return None;
        }
        Some((scheme, dom))
    };
    let (Some((sa, da)), Some((sb, db))) = (doc_of(scope, win_a), doc_of(scope, win_b)) else {
        return false;
    };
    sa == sb && da == db
}

pub(crate) fn is_same_origin_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if is_sandboxed_opaque(scope, el) {
        return false;
    }
    let inc = active_incumbent_window(scope, global);
    let caller_origin = window_origin(scope, global, inc, "");
    let host_origin = page_origin(scope, global, "");
    let caller_is_host_realm = inc.is_none_or(|w| w.strict_equals(global.into()));
    let committed_doc_url = prop_obj(scope, el, "_iframeDoc")
        .and_then(|d| get_prop(scope, d, "_url"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope));
    let has_committed_doc = committed_doc_url.is_some();
    let frame_url = committed_doc_url
        .or_else(|| {
            get_prop(scope, el, "src")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_default();
    let inherits_parent_origin = if has_committed_doc {
        url_inherits_parent_origin(&frame_url)
    } else {
        el_attr_native(scope, el, "srcdoc").is_some() || url_inherits_parent_origin(&frame_url)
    };
    let either_domain_set = |sc: &mut v8::PinScope<'_, '_>, tw: Option<Local<'_, v8::Object>>| {
        let has_ds = |sc2: &mut v8::PinScope<'_, '_>, w: Option<Local<'_, v8::Object>>| {
            let wo = w.unwrap_or(global);
            let rw = if wo.is_proxy() {
                let Some(fe) = super::iframe_proxy::unwrap_window_proxy_el(sc2, global, wo) else {
                    return false;
                };
                let Some(iw) =
                    crate::webidl::core::v8_util::priv_get_obj(sc2, fe, b"diting#iframeWin")
                        .or_else(|| prop_obj(sc2, fe, "_iframeWin"))
                else {
                    return false;
                };
                iw
            } else {
                wo
            };
            prop_obj(sc2, rw, "document").is_some_and(|d| prop_bool(sc2, d, "_domainSet"))
        };
        has_ds(sc, inc) || has_ds(sc, tw)
    };
    let target_win = prop_obj(scope, el, "_iframeWin");
    if inc.is_some_and(|iw| target_win.is_some_and(|tw| iw.strict_equals(tw.into()))) {
        return true;
    }
    if inherits_parent_origin {
        let parent_win = if prop_bool(scope, el, "_isAuxPopup") {
            prop_obj(scope, el, "_parentWin")
        } else {
            parent_frame_el(scope, el)
                .and_then(|pfe| prop_obj(scope, pfe, "_iframeWin"))
                .or_else(|| prop_obj(scope, el, "_parentWin"))
        };
        let inherited_origin = parent_win
            .map(|pw| window_origin(scope, global, Some(pw), ""))
            .unwrap_or_else(|| host_origin.clone());
        if caller_origin == "null" {
            let copied_from_inc = inc.is_some_and(|w| {
                let mut cur = parent_win;
                for _ in 0..8 {
                    let Some(pw) = cur else {
                        break;
                    };
                    if w.strict_equals(pw.into()) {
                        return true;
                    }
                    let Some(pfe) = frame_el_of_win(scope, pw) else {
                        break;
                    };
                    if is_sandboxed_opaque(scope, pfe) {
                        break;
                    }
                    cur = if prop_bool(scope, pfe, "_isAuxPopup") {
                        prop_obj(scope, pfe, "_parentWin")
                    } else {
                        parent_frame_el(scope, pfe)
                            .and_then(|gfe| prop_obj(scope, gfe, "_iframeWin"))
                    };
                }
                false
            });
            return inherited_origin == "null"
                && (caller_is_host_realm
                    || copied_from_inc
                    || inc.is_some_and(|w| {
                        prop_obj(scope, w, "frameElement")
                            .is_some_and(|fe| !is_sandboxed_opaque(scope, fe))
                    }));
        }
        if !caller_origin.is_empty()
            && caller_origin == inherited_origin
            && !either_domain_set(scope, target_win)
        {
            return true;
        }
        return is_same_origin_domain_windows(scope, global, inc, target_win);
    }
    if frame_url
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"blob:"))
        && let Some(blob_part) = prop_str(scope, el, "_blobCreatorPart").filter(|s| !s.is_empty())
    {
        let (_, caller_part) =
            crate::webidl::worker::worker_core::context_partition_key_for_win(scope, global, inc);
        if caller_part == blob_part {
            return true;
        }
    }
    if caller_origin.is_empty() || caller_origin == "null" {
        return false;
    }
    let Some(fo) = parse_origin_rust(&frame_url) else {
        return false;
    };
    if fo != "null" && caller_origin == fo && !either_domain_set(scope, target_win) {
        return true;
    }
    is_same_origin_domain_windows(scope, global, inc, target_win)
}

pub(crate) fn find_named_child_frame<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    want_name: &str,
) -> Option<Local<'s, v8::Value>> {
    if want_name.is_empty() {
        return None;
    }
    let frames = prop_arr(scope, win, "__ditingFrames")?;
    let nk = v8_str(scope, "name");
    for i in 0..frames.length() {
        let Some(el) = idx_obj(scope, frames, i) else {
            continue;
        };
        let nm = call_method(scope, el, "getAttribute", &[nk.into()])
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if nm == want_name {
            return frame_window_face_for(scope, global, el);
        }
    }
    None
}

pub(crate) fn compute_iframe_coi(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner_el: Local<'_, v8::Value>,
    frame_origin: &str,
) -> bool {
    let parent_coi = prop_bool(scope, global, "crossOriginIsolated");
    if !parent_coi || frame_origin == "null" {
        return false;
    }
    let parent_origin = prop_str(scope, global, "origin").unwrap_or_default();
    if parent_origin.is_empty() || frame_origin != parent_origin {
        return false;
    }
    let allow_attr = as_obj(owner_el)
        .and_then(|o| {
            let ak = v8_str(scope, "allow");
            call_method(scope, o, "getAttribute", &[ak.into()])
        })
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    !allow_attr.split(';').any(|part| {
        let mut toks = part.split_ascii_whitespace();
        toks.next() == Some("cross-origin-isolated") && toks.any(|t| t == "'none'")
    })
}

/// HTML §7.3.1.1: returns true iff the browsing context associated with
/// `(owner_win, owner_doc)` is still fully active (attached to the document
/// tree, not closed, and still hosting `owner_doc` if captured at creation time).
pub(crate) fn is_win_doc_fully_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner_win: Option<Local<'_, v8::Object>>,
    owner_doc: Option<Local<'_, v8::Object>>,
) -> bool {
    let Some(raw_win) = owner_win else {
        return !prop_bool(scope, global, "_closing");
    };
    let ow = super::iframe_context::unwrap_iframe_win(scope, Local::new(scope, raw_win));
    if ow.strict_equals(global.into()) {
        return !prop_bool(scope, global, "_closing");
    }
    if prop_bool(scope, ow, "closed") {
        return false;
    }
    let Some(fe) = frame_el_of_win(scope, ow) else {
        return true;
    };
    let is_aux = prop_bool(scope, fe, "_isAuxPopup");
    if !is_aux {
        if !prop_bool(scope, fe, "_iframeRegistered") {
            return false;
        }
        let parent_is_top =
            prop_obj(scope, fe, "_parentWin").is_none_or(|pw| pw.strict_equals(global.into()));
        if parent_is_top && !prop_bool(scope, fe, "isConnected") {
            return false;
        }
    }
    if let Some(od) = owner_doc {
        let cur_doc = prop_obj(scope, fe, "_iframeDoc");
        if !cur_doc.is_some_and(|d| d.strict_equals(od.into())) {
            return false;
        }
    }
    let mut cur_fe = fe;
    for _ in 0..16 {
        let Some(pw) = prop_obj(scope, cur_fe, "_parentWin") else {
            break;
        };
        if pw.strict_equals(global.into()) {
            break;
        }
        if prop_bool(scope, pw, "closed") {
            return false;
        }
        let Some(pfe) = frame_el_of_win(scope, pw) else {
            break;
        };
        if !prop_bool(scope, pfe, "_isAuxPopup") && !prop_bool(scope, pfe, "_iframeRegistered") {
            return false;
        }
        cur_fe = pfe;
    }
    true
}

/// HTML §6.6.1 `document.hasFocus()` for an iframe document: returns `true`
/// when the iframe is connected/fully active, visible, and the top-level
/// document has focus; `false` for detached, closed, hidden, or unloaded frames.
pub(crate) fn iframe_doc_has_focus(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> bool {
    if prop_bool(scope, doc, "hidden") {
        return false;
    }
    let top_g = super::iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
    let win = crate::dom_wrapper::iframe_fast_doc_win(scope, doc)
        .or_else(|| prop_obj(scope, doc, "_win"));
    if win.is_none() || !is_win_doc_fully_active(scope, top_g, win, Some(doc)) {
        return false;
    }
    let Some(top_doc) = prop_obj(scope, top_g, "document") else {
        return true;
    };
    if prop_bool(scope, top_doc, "hidden") {
        return false;
    }
    if get_prop(scope, top_doc, "hasFocus").is_some_and(|v| v.is_function()) {
        v8::tc_scope!(let tc, scope);
        let res = call_method(tc, top_doc, "hasFocus", &[]);
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
            return true;
        }
        return res.is_none_or(|v| v.boolean_value(tc));
    }
    true
}

pub(crate) fn apply_referrer_policy_str(
    policy_opt: Option<&str>,
    init_ref: &str,
    target_url: &str,
) -> String {
    if init_ref.is_empty() || init_ref.starts_with("about:") {
        return String::new();
    }
    let policy = policy_opt
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|p| {
            matches!(
                p.as_str(),
                "no-referrer"
                    | "no-referrer-when-downgrade"
                    | "origin"
                    | "origin-when-cross-origin"
                    | "same-origin"
                    | "strict-origin"
                    | "strict-origin-when-cross-origin"
                    | "unsafe-url"
            )
        });
    let policy = policy
        .as_deref()
        .unwrap_or("strict-origin-when-cross-origin");
    if policy == "no-referrer" {
        return String::new();
    }
    let Ok(ref_u) = url::Url::parse(init_ref) else {
        return init_ref.split('#').next().unwrap_or(init_ref).to_string();
    };
    if !matches!(ref_u.scheme(), "http" | "https") {
        return String::new();
    }
    let Ok(tgt_u) = url::Url::parse(target_url) else {
        return init_ref.split('#').next().unwrap_or(init_ref).to_string();
    };
    if !matches!(tgt_u.scheme(), "http" | "https") {
        return String::new();
    }
    let full = {
        let mut u = ref_u.clone();
        u.set_fragment(None);
        let _ = u.set_username("");
        let _ = u.set_password(None);
        u.to_string()
    };
    let origin = format!("{}/", ref_u.origin().ascii_serialization());
    let same_origin = ref_u.origin() == tgt_u.origin();
    let downgrade = ref_u.scheme() == "https" && tgt_u.scheme() != "https";
    match policy {
        "unsafe-url" => full,
        "origin" => origin,
        "same-origin" => {
            if same_origin {
                full
            } else {
                String::new()
            }
        }
        "strict-origin" => {
            if downgrade {
                String::new()
            } else {
                origin
            }
        }
        "no-referrer-when-downgrade" => {
            if downgrade {
                String::new()
            } else {
                full
            }
        }
        "origin-when-cross-origin" => {
            if same_origin {
                full
            } else {
                origin
            }
        }
        _ => {
            // strict-origin-when-cross-origin (default)
            if same_origin {
                full
            } else if downgrade {
                String::new()
            } else {
                origin
            }
        }
    }
}

/// Apply W3C Referrer Policy §8.3 (defaulting to
/// `strict-origin-when-cross-origin` unless the `<iframe>` carries an explicit
/// valid `referrerpolicy` attribute) when deriving `document.referrer` for a
/// navigated iframe document.
pub(crate) fn compute_iframe_referrer(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    init_ref: &str,
    target_url: &str,
) -> String {
    let attr_policy = el_attr_native(scope, el, "referrerpolicy");
    apply_referrer_policy_str(attr_policy.as_deref(), init_ref, target_url)
}

#[cfg(test)]
mod tests {
    use super::apply_referrer_policy_str;

    #[test]
    fn iframe_referrer_policy_matrix() {
        let src = "https://h5.ele.me/order/detail?id=42#sec";
        let xo_https = "https://baxia.alicdn.com/captcha.html";
        let xo_http = "http://baxia.alicdn.com/captcha.html";
        let so_https = "https://h5.ele.me/other";

        assert_eq!(
            apply_referrer_policy_str(None, src, xo_https),
            "https://h5.ele.me/"
        );
        assert_eq!(apply_referrer_policy_str(None, src, xo_http), "");
        assert_eq!(
            apply_referrer_policy_str(None, src, so_https),
            "https://h5.ele.me/order/detail?id=42"
        );
        assert_eq!(
            apply_referrer_policy_str(Some("unsafe-url"), src, xo_https),
            "https://h5.ele.me/order/detail?id=42"
        );
        assert_eq!(
            apply_referrer_policy_str(Some("no-referrer"), src, xo_https),
            ""
        );
        assert_eq!(
            apply_referrer_policy_str(Some("origin"), src, so_https),
            "https://h5.ele.me/"
        );
        assert_eq!(
            apply_referrer_policy_str(Some("same-origin"), src, xo_https),
            ""
        );
        assert_eq!(
            apply_referrer_policy_str(Some("same-origin"), src, so_https),
            "https://h5.ele.me/order/detail?id=42"
        );
    }
}
