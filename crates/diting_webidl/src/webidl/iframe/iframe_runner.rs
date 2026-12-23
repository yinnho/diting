//! Native `srcdoc` / fetched `<iframe>` subdocument script runner
//! (`_runSrcdocScripts`, `eval_in_frame`, `finish_srcdoc`), split out of
//! `iframe_registry_d1l.rs`.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_bool, idx_i32, idx_obj, idx_str, idx_str_lossy, idx_u32,
    priv_call, priv_get, priv_set, prop_bool, prop_fn, prop_i32, prop_obj, prop_str, prop_u32,
    set_prop_bool, set_prop_str, webidl_cb,
};
use v8::{self, Local};

use super::iframe_registry::{attach_frame_to, ir_state};
use super::iframe_scripts as isc;
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};

pub(crate) fn is_seq_live(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
) -> bool {
    if seq.is_undefined() {
        return true;
    }
    get_prop(scope, el, "_iframeLoadSeq").is_some_and(|v| v.strict_equals(seq))
}

fn adj_inflight_iframes(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    delta: i32,
) {
    let cur = priv_get(scope, global, b"diting#g:inflightIframes")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let next = (cur + delta).max(0);
    let nv: Local<v8::Value> = v8::Integer::new(scope, next).into();
    priv_set(scope, global, b"diting#g:inflightIframes", nv);
}

fn begin_srcdoc_inflight<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    adj_inflight_iframes(scope, global, 1);
    let g = v8::Array::new(scope, 1);
    let t = v8::Boolean::new(scope, true);
    g.set_index(scope, 0, t.into());
    g
}

fn end_srcdoc_inflight(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    guard: Option<Local<'_, v8::Array>>,
) {
    let Some(guard) = guard else {
        return;
    };
    if idx_bool(scope, guard, 0) {
        let f = v8::Boolean::new(scope, false);
        guard.set_index(scope, 0, f.into());
        adj_inflight_iframes(scope, global, -1);
    }
}

pub(crate) fn dispatch_script_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script_el: Local<'_, v8::Object>,
    ev_type: &str,
) {
    if let Some(ev_ctor) = prop_fn(scope, global, "Event") {
        let ty = v8_str(scope, ev_type);
        v8::tc_scope!(let tc, scope);
        if let Some(ev) = ev_ctor.new_instance(tc, &[ty.into()]) {
            let _ = call_method(tc, script_el, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn dispatch_frame_event(
    scope: &mut v8::PinScope<'_, '_>,
    ev_ctor: Local<'_, v8::Function>,
    target: Local<'_, v8::Object>,
    ev_type: &str,
    bubbles: bool,
) {
    let ty = v8_str(scope, ev_type);
    let init = v8::Object::new(scope);
    let b = v8::Boolean::new(scope, bubbles);
    let c = v8::Boolean::new(scope, false);
    set_prop(scope, init, "bubbles", b.into());
    set_prop(scope, init, "cancelable", c.into());
    v8::tc_scope!(let tc, scope);
    if let Some(ev) = ev_ctor.new_instance(tc, &[ty.into(), init.into()]) {
        let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
    }
}

pub(crate) enum IframeFetchDisposition {
    CommitDoc,
    NonDocSubres,
    Download,
}

pub(crate) fn navigable_initiator_of_el(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> &'static str {
    get_prop(scope, el, "tagName")
        .and_then(|v| v.to_string(scope))
        .map(|s| {
            let t = s.to_rust_string_lossy(scope);
            if t.eq_ignore_ascii_case("frame") {
                "frame"
            } else if t.eq_ignore_ascii_case("object") {
                "object"
            } else if t.eq_ignore_ascii_case("embed") {
                "embed"
            } else {
                "iframe"
            }
        })
        .unwrap_or("iframe")
}

pub(crate) fn extract_iframe_resp_headers(
    scope: &mut v8::PinScope<'_, '_>,
    parsed: Option<Local<'_, v8::Object>>,
) -> (String, String, String, String) {
    let mut ct = String::new();
    let mut cd = String::new();
    let mut csp = String::new();
    let mut xfo = String::new();
    if let Some(hdrs) = parsed
        .and_then(|p| get_prop(scope, p, "headers"))
        .and_then(as_obj)
    {
        if let Some(names) = hdrs.get_own_property_names(scope, Default::default()) {
            for i in 0..names.length() {
                if let Some(k) = names.get_index(scope, i) {
                    let ks = k.to_rust_string_lossy(scope);
                    if ks.eq_ignore_ascii_case("content-type") {
                        ct = hdrs
                            .get(scope, k)
                            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
                            .unwrap_or_default();
                    } else if ks.eq_ignore_ascii_case("content-disposition") {
                        cd = hdrs
                            .get(scope, k)
                            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
                            .unwrap_or_default();
                    } else if ks.eq_ignore_ascii_case("content-security-policy") {
                        csp = hdrs
                            .get(scope, k)
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                    } else if ks.eq_ignore_ascii_case("x-frame-options") {
                        xfo = hdrs
                            .get(scope, k)
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                    }
                }
            }
        }
    }
    (ct, cd, csp, xfo)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_iframe_fetch_rt_and_disposition(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    full_url: &str,
    page_orig_fallback: &str,
    t0: f64,
    report_rt: bool,
    status: i32,
    parsed: Option<Local<'_, v8::Object>>,
    ct: &str,
    cd_hdr: &str,
) -> IframeFetchDisposition {
    let ct_essence = ct.split(';').next().unwrap_or("").trim();
    let is_attachment = cd_hdr
        .split(';')
        .next()
        .is_some_and(|tok| tok.trim().eq_ignore_ascii_case("attachment"));
    let is_download = (200..=399).contains(&status)
        && (is_attachment
            || ct.contains("pdf")
            || ct.contains("wordprocessingml")
            || ct_essence == "application/octet-stream");
    if is_download {
        return IframeFetchDisposition::Download;
    }

    let initiator = navigable_initiator_of_el(scope, el);
    let is_obj_or_embed = initiator == "object" || initiator == "embed";
    let is_non_doc_subres = is_obj_or_embed
        && (200..=399).contains(&status)
        && !ct_essence.is_empty()
        && !matches!(
            ct_essence,
            "text/html" | "application/xhtml+xml" | "text/plain" | "application/xml" | "text/xml"
        );

    if report_rt && !full_url.is_empty() && !full_url.starts_with("about:") {
        let (tp, po_owner, ph_owner) =
            crate::webidl::perf::perf_rt::owner_rt_context(scope, global, el);
        let eff_page_orig = if !po_owner.is_empty() {
            po_owner.as_str()
        } else {
            page_orig_fallback
        };
        let is_cross = url::Url::parse(full_url)
            .ok()
            .map(|u| u.origin().ascii_serialization())
            .is_some_and(|o| !o.is_empty() && o != eff_page_orig);
        let tao_passed = if !is_cross {
            true
        } else if let Some(p) = parsed {
            let explicit = get_prop(scope, p, "taoPassed")
                .filter(|v| v.is_boolean())
                .map(|v| v.boolean_value(scope));
            explicit.unwrap_or_else(|| {
                get_prop(scope, p, "headers")
                    .and_then(as_obj)
                    .and_then(|h| {
                        let names = h.get_own_property_names(scope, Default::default())?;
                        for i in 0..names.length() {
                            if let Some(k) = names.get_index(scope, i) {
                                if k.to_rust_string_lossy(scope)
                                    .eq_ignore_ascii_case("timing-allow-origin")
                                {
                                    return h.get(scope, k).map(|v| v.to_rust_string_lossy(scope));
                                }
                            }
                        }
                        None
                    })
                    .is_some_and(|v| {
                        crate::webidl::perf::perf_rt::tao_header_allows(&v, eff_page_orig)
                    })
            })
        } else {
            false
        };
        let opts = v8::Object::new(scope);
        if is_cross {
            set_prop_bool(scope, opts, "isOpaqueNoCors", true);
        }
        crate::webidl::perf::perf_rt::apply_owner_rt_opts(
            scope,
            opts,
            tp,
            eff_page_orig,
            &ph_owner,
        );
        let t0v: Local<v8::Value> = v8::Number::new(scope, t0).into();
        let uv: Local<v8::Value> = v8_str(scope, full_url).into();
        let iv: Local<v8::Value> = v8_str(scope, initiator).into();
        let pv: Local<v8::Value> = parsed
            .map(|p| p.into())
            .unwrap_or_else(|| v8::null(scope).into());
        // Resource Timing §4.5: cross-origin TAO-fail navigable responses report
        // fallback timing anchored to the container's load event.
        if !is_non_doc_subres && (200..=399).contains(&status) && is_cross && !tao_passed {
            let deferred = v8::Array::new(scope, 5);
            deferred.set_index(scope, 0, t0v);
            deferred.set_index(scope, 1, uv);
            deferred.set_index(scope, 2, iv);
            deferred.set_index(scope, 3, pv);
            deferred.set_index(scope, 4, opts.into());
            set_prop(scope, el, "_ditingDeferredFallbackRt", deferred.into());
        } else {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            set_prop(scope, el, "_ditingDeferredFallbackRt", undef);
            v8::tc_scope!(let tc, scope);
            let _ = call_global(
                tc,
                global,
                "__recordFetchTiming",
                &[t0v, uv, iv, pv, opts.into()],
            );
        }
    }

    if is_non_doc_subres {
        IframeFetchDisposition::NonDocSubres
    } else {
        IframeFetchDisposition::CommitDoc
    }
}

/// Parse an HTML `<meta http-equiv="refresh" content="...">` value per
/// HTML Living Standard §4.2.5.3 ("Pragma directives").
///
/// Returns `Some((delay_seconds, optional_target_url))` when valid, supporting
/// fractional delays, `;` or `,` delimiters, optional `url=` prefix, and
/// single/double quoted URLs.
pub fn parse_meta_refresh_seconds(content: &str) -> Option<(f64, Option<String>)> {
    let s = content.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let bytes = s.as_bytes();
    let int_len = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if int_len == 0 {
        return None;
    }
    let mut num_end = int_len;
    if bytes.get(num_end) == Some(&b'.') {
        let frac_len = bytes[num_end + 1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if frac_len > 0 {
            num_end += 1 + frac_len;
        }
    }
    let delay_secs: f64 = s[..num_end].parse().ok()?;
    if !delay_secs.is_finite() || delay_secs < 0.0 {
        return None;
    }
    // HTML §4.2.5.3 step 8: skip any remaining ASCII digits and U+002E FULL STOP.
    let mut rest = &s[num_end..];
    rest = rest.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if rest.is_empty() {
        return Some((delay_secs, None));
    }
    let sep = rest.as_bytes()[0];
    if sep != b';' && sep != b',' {
        return None;
    }
    rest = rest[1..].trim_start_matches(|c: char| c.is_ascii_whitespace());
    if rest.is_empty() {
        return Some((delay_secs, None));
    }
    // Optional `url` + optional whitespace + `=` (only consumed when `=` is present,
    // so relative targets like `0; url-guide.html` stay intact).
    if rest
        .as_bytes()
        .get(..3)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"url"))
    {
        let after_url = rest[3..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        if let Some(after_eq) = after_url.strip_prefix('=') {
            rest = after_eq.trim_start_matches(|c: char| c.is_ascii_whitespace());
        }
    }
    if let Some(quote) = rest.chars().next().filter(|&c| c == '\'' || c == '"') {
        let inner = &rest[quote.len_utf8()..];
        rest = match inner.find(quote) {
            Some(end) => &inner[..end],
            None => inner,
        };
    }
    let cleaned: String = rest
        .chars()
        .filter(|&c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let trimmed = cleaned.trim_matches(|c: char| c.is_ascii_whitespace());
    if trimmed.is_empty() {
        Some((delay_secs, None))
    } else {
        Some((delay_secs, Some(trimmed.to_string())))
    }
}

/// HTML §4.2.5.3 declarative `<meta http-equiv="refresh">` content parser.
/// Returns `(delay_ms, target_url_opt)`.
pub(crate) fn parse_meta_refresh_content(content: &str) -> Option<(u64, Option<String>)> {
    let (secs, target) = parse_meta_refresh_seconds(content)?;
    let delay_ms = (secs.clamp(0.0, 60.0) * 1000.0).round() as u64;
    Some((delay_ms, target))
}

fn schedule_iframe_meta_refresh(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
) {
    let Some(root) = prop_obj(scope, doc, "_root") else {
        return;
    };
    let sel = v8_str(scope, "meta[http-equiv]");
    let Some(list) = call_method(scope, root, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        return;
    };
    let len = prop_u32(scope, list, "length").unwrap_or(0);
    let he_k = v8_str(scope, "http-equiv");
    let ct_k = v8_str(scope, "content");
    for i in 0..len {
        let Some(meta) = idx_obj(scope, list, i) else {
            continue;
        };
        let he = call_method(scope, meta, "getAttribute", &[he_k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !he.trim().eq_ignore_ascii_case("refresh") {
            continue;
        }
        let content = call_method(scope, meta, "getAttribute", &[ct_k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let Some((delay_ms, target_opt)) = parse_meta_refresh_content(&content) else {
            continue;
        };
        let target = target_opt.unwrap_or_else(|| prop_str(scope, win, "_url").unwrap_or_default());
        if target.is_empty() {
            continue;
        }
        if let Some(st_fn) = prop_fn(scope, global, "setTimeout") {
            let mctx = v8::Array::new(scope, 5);
            mctx.set_index(scope, 0, v8::Integer::new(scope, 13).into());
            mctx.set_index(scope, 1, el.into());
            mctx.set_index(scope, 2, win.into());
            mctx.set_index(scope, 3, seq);
            let tv = v8_str(scope, &target);
            mctx.set_index(scope, 4, tv.into());
            let cb = mk_fn(scope, cb_run_srcdoc_cb, "", 0, mctx.into());
            let dv = v8::Number::new(scope, delay_ms as f64);
            let _ = st_fn.call(scope, global.into(), &[cb.into(), dv.into()]);
        }
        break;
    }
}

/// Single-stack parser `<img>` loader for elements parsed inside an iframe or
/// auxiliary popup (`srcdoc`, `blob:`, `data:`, `document.write`, `innerHTML`).
/// Returns the number of eager images booted.
pub(crate) fn boot_iframe_parser_images_in_with_barrier(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
    barrier_cb: Option<Local<'_, v8::Function>>,
) -> i32 {
    v8::tc_scope!(let tc, scope);
    let sel = v8_str(tc, "img");
    let Some(list) = call_method(tc, root, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        if tc.has_caught() {
            tc.reset();
        }
        return 0;
    };
    let lk = v8_str(tc, "loading");
    let len = prop_u32(tc, list, "length").unwrap_or(0);
    let mut booted = 0i32;
    for i in 0..len {
        let Some(img) = idx_obj(tc, list, i) else {
            continue;
        };
        if prop_bool(tc, img, "_ditingIframeImgBooted") || prop_bool(tc, img, "_ditingRtBooted") {
            continue;
        }
        let is_lazy = call_method(tc, img, "getAttribute", &[lk.into()])
            .filter(|v| v.is_string())
            .is_some_and(|v| {
                v.to_rust_string_lossy(tc)
                    .trim()
                    .eq_ignore_ascii_case("lazy")
            });
        if is_lazy {
            continue;
        }
        set_prop_bool(tc, img, "_ditingIframeImgBooted", true);
        if let Some(cb) = barrier_cb {
            crate::webidl::html::htmlelem_img_win::set_img_barrier_cb(tc, img, cb);
            booted += 1;
        }
        crate::webidl::html::htmlelem_img_win::trigger_img_load(tc, global, img);
    }
    if tc.has_caught() {
        tc.reset();
    }
    booted
}

pub(crate) fn boot_iframe_parser_images_in(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
) {
    let _ = boot_iframe_parser_images_in_with_barrier(scope, global, root, None);
}

pub(crate) fn boot_iframe_parser_images(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) {
    if let Some(root) = prop_obj(scope, doc, "_root") {
        boot_iframe_parser_images_in(scope, global, root);
    }
}

fn finish_srcdoc_load(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
    guard: Option<Local<'_, v8::Array>>,
) {
    end_srcdoc_inflight(scope, global, guard);
    if !is_seq_live(scope, el, seq) {
        return;
    }
    let ev_ctor = prop_fn(scope, global, "Event");
    let doc = prop_obj(scope, el, "_iframeDoc");
    let win = prop_obj(scope, el, "_iframeWin");
    if let (Some(doc), Some(win), Some(ev_ctor)) = (doc, win, ev_ctor) {
        let saved_inc = super::iframe_nav::swap_incumbent_window(scope, global, win.into());
        if is_seq_live(scope, el, seq) {
            set_prop_str(scope, doc, "_readyState", "complete");
            if let Some(wperf) = prop_obj(scope, win, "performance") {
                crate::webidl::perf::perf_api::stamp_perf_lifecycle_timing(
                    scope, global, wperf, "complete",
                );
            }
            dispatch_frame_event(scope, ev_ctor, doc, "readystatechange", false);
            if get_prop(scope, win, "onload").is_none_or(|v| v.is_null_or_undefined())
                && !super::iframe_nav::is_sandboxed_no_scripts(scope, el)
            {
                let onload_k = v8_str(scope, "onload");
                if let Some(body) = prop_obj(scope, doc, "body") {
                    if let Some(code) = call_method(scope, body, "getAttribute", &[onload_k.into()])
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .filter(|s| !s.trim().is_empty())
                    {
                        if crate::webidl::security::csp_report::check_iframe_script_attr_csp(
                            scope,
                            global,
                            doc,
                            Some(body),
                            &code,
                        ) {
                            let nl = v8::null(scope);
                            eval_in_frame(scope, global, el, doc, win, seq, nl.into(), &code, None);
                        }
                    }
                }
            }
            if is_seq_live(scope, el, seq) {
                let win_et = super::iframe_proxy::event_target_for_iframe_win(scope, global, win);
                dispatch_frame_event(scope, ev_ctor, win_et, "load", false);
                if let Some(wperf) = prop_obj(scope, win, "performance") {
                    crate::webidl::perf::perf_api::stamp_perf_lifecycle_timing(
                        scope, global, wperf, "load-end",
                    );
                }
                if is_seq_live(scope, el, seq)
                    && !super::iframe_nav::is_sandboxed_no_scripts(scope, el)
                {
                    let ps_k = v8_str(scope, "onpageshow");
                    if let Some(body) = prop_obj(scope, doc, "body") {
                        if let Some(code) = call_method(scope, body, "getAttribute", &[ps_k.into()])
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .filter(|s| !s.trim().is_empty())
                        {
                            if crate::webidl::security::csp_report::check_iframe_script_attr_csp(
                                scope,
                                global,
                                doc,
                                Some(body),
                                &code,
                            ) {
                                let nl = v8::null(scope);
                                eval_in_frame(
                                    scope,
                                    global,
                                    el,
                                    doc,
                                    win,
                                    seq,
                                    nl.into(),
                                    &code,
                                    None,
                                );
                            }
                        }
                    }
                    if is_seq_live(scope, el, seq) {
                        let ps_ctor =
                            prop_fn(scope, global, "PageTransitionEvent").unwrap_or(ev_ctor);
                        dispatch_frame_event(scope, ps_ctor, win_et, "pageshow", false);
                    }
                }
            }
            if is_seq_live(scope, el, seq) {
                let frame_url = crate::webidl::core::v8_util::prop_str_lossy(scope, doc, "_url")
                    .or_else(|| crate::webidl::core::v8_util::prop_str_lossy(scope, win, "_url"))
                    .unwrap_or_default();
                if frame_url.contains('#') {
                    crate::webidl::window::window_shims::loc_scroll_to_fragment_on(
                        scope, global, doc, &frame_url, false,
                    );
                }
            }
        }
        super::iframe_nav::restore_incumbent_window(scope, global, saved_inc);
        if is_seq_live(scope, el, seq) {
            schedule_iframe_meta_refresh(scope, global, el, doc, win, seq);
        }
    }
    if !is_seq_live(scope, el, seq) {
        return;
    }
    // Emit any deferred cross-origin TAO-fail fallback RT entry right before
    // container `load` so its `duration` / `responseEnd` reflects child load.
    if let Some(def_arr) = get_prop(scope, el, "_ditingDeferredFallbackRt").and_then(as_arr) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        set_prop(scope, el, "_ditingDeferredFallbackRt", undef);
        if let (Some(a0), Some(a1), Some(a2), Some(a3), Some(a4)) = (
            def_arr.get_index(scope, 0),
            def_arr.get_index(scope, 1),
            def_arr.get_index(scope, 2),
            def_arr.get_index(scope, 3),
            def_arr.get_index(scope, 4),
        ) {
            v8::tc_scope!(let tc, scope);
            let _ = call_global(tc, global, "__recordFetchTiming", &[a0, a1, a2, a3, a4]);
        }
    }
    if priv_get(scope, global, b"diting#g:frameEvent").is_some_and(|v| v.is_function()) {
        let nk = v8_str(scope, "navigated");
        v8::tc_scope!(let tc, scope);
        let _ = priv_call(tc, global, b"diting#g:frameEvent", &[nk.into(), el.into()]);
    }
    if let Some(ev_ctor) = ev_ctor {
        let owner_win = super::iframe_origin::parent_frame_el(scope, el)
            .and_then(|pfe| prop_obj(scope, pfe, "_iframeWin"));
        if let Some(ow) = owner_win {
            let is_xo = super::iframe_context::is_win_xo_or_sb(scope, ow);
            let saved = super::iframe_nav::swap_incumbent_window(scope, global, ow.into());
            {
                let _xo_guard = crate::realm_state::enter_xo_child_guard(scope, is_xo);
                dispatch_frame_event(scope, ev_ctor, el, "load", false);
            }
            super::iframe_nav::restore_incumbent_window(scope, global, saved);
        } else {
            dispatch_frame_event(scope, ev_ctor, el, "load", false);
        }
    }
}

fn finish_srcdoc_dcl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
    guard: Option<Local<'_, v8::Array>>,
) {
    if !is_seq_live(scope, el, seq) {
        end_srcdoc_inflight(scope, global, guard);
        return;
    }
    let ev_ctor = prop_fn(scope, global, "Event");
    let doc = prop_obj(scope, el, "_iframeDoc");
    let win = prop_obj(scope, el, "_iframeWin");
    if let (Some(doc), Some(win), Some(ev_ctor)) = (doc, win, ev_ctor) {
        let saved_inc = super::iframe_nav::swap_incumbent_window(scope, global, win.into());
        set_prop_str(scope, doc, "_readyState", "interactive");
        if let Some(wperf) = prop_obj(scope, win, "performance") {
            crate::webidl::perf::perf_api::stamp_perf_lifecycle_timing(
                scope,
                global,
                wperf,
                "interactive",
            );
        }
        dispatch_frame_event(scope, ev_ctor, doc, "readystatechange", false);
        if is_seq_live(scope, el, seq) {
            dispatch_frame_event(scope, ev_ctor, doc, "DOMContentLoaded", true);
            if let Some(wperf) = prop_obj(scope, win, "performance") {
                crate::webidl::perf::perf_api::stamp_perf_lifecycle_timing(
                    scope, global, wperf, "dcl-end",
                );
            }
        }
        super::iframe_nav::restore_incumbent_window(scope, global, saved_inc);
        if !is_seq_live(scope, el, seq) {
            end_srcdoc_inflight(scope, global, guard);
            return;
        }
        // Barrier state: [0: kind=12, 1: remaining_i32, 2: done_bool, 3: el, 4: seq, 5: guard]
        let bctx = v8::Array::new(scope, 6);
        bctx.set_index(scope, 0, v8::Integer::new(scope, 12).into());
        bctx.set_index(scope, 1, v8::Integer::new(scope, 0).into());
        bctx.set_index(scope, 2, v8::Boolean::new(scope, false).into());
        bctx.set_index(scope, 3, el.into());
        bctx.set_index(scope, 4, seq);
        if let Some(g) = guard {
            bctx.set_index(scope, 5, g.into());
        } else {
            bctx.set_index(scope, 5, v8::undefined(scope).into());
        }
        let tick_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, bctx.into());
        let mut pending = 0i32;
        if let Some(root) = prop_obj(scope, doc, "_root") {
            pending +=
                boot_iframe_parser_images_in_with_barrier(scope, global, root, Some(tick_fn));
        }
        if crate::webidl::html::htmlelem_img_win::wait_doc_inflight_imgs(scope, doc, tick_fn) {
            pending += 1;
        }
        if crate::webidl::dom::domhit_subres::boot_iframe_stylesheets(
            scope, global, doc, win, tick_fn,
        ) {
            pending += 1;
        }
        if crate::webidl::dom::domhit_subres::boot_doc_css_resources(
            scope,
            global,
            doc,
            Some(tick_fn),
        ) {
            pending += 1;
        }
        if pending > 0 {
            bctx.set_index(scope, 1, v8::Integer::new(scope, pending).into());
            // Safety cap so unreachable subresources never stall iframe load indefinitely.
            if let Some(st_fn) = prop_fn(scope, global, "setTimeout") {
                let to_ctx = v8::Array::new(scope, 2);
                to_ctx.set_index(scope, 0, v8::Integer::new(scope, 14).into());
                to_ctx.set_index(scope, 1, bctx.into());
                let to_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, to_ctx.into());
                let ms = v8::Integer::new(scope, 5000);
                let _ = st_fn.call(scope, global.into(), &[to_fn.into(), ms.into()]);
            }
            return;
        }
    }
    finish_srcdoc_load(scope, global, el, seq, guard);
}

pub(crate) fn resolve_iframe_module_url(spec: &str, base_url: &str) -> String {
    if spec.starts_with("http://")
        || spec.starts_with("https://")
        || spec.starts_with("data:")
        || spec.starts_with("blob:")
    {
        return spec.to_string();
    }
    url::Url::parse(base_url)
        .ok()
        .and_then(|b| b.join(spec).ok())
        .map(|u| u.to_string())
        .unwrap_or_else(|| spec.to_string())
}

pub(crate) use super::iframe_module::eval_module_in_frame;
pub(crate) use crate::webidl::core::v8_util::promise_reject as iframe_promise_reject;

pub(crate) fn attach_iframe_module_error_handler<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    promise_val: Local<'s, v8::Value>,
    win: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    s_el: Option<Local<'_, v8::Object>>,
    fire_load: bool,
) -> Option<Local<'s, v8::Value>> {
    let p_obj = as_obj(promise_val)?;
    let flv = v8::Boolean::new(scope, fire_load);
    let ok_ctx = v8::Array::new(scope, 4);
    let k8 = v8::Integer::new(scope, 8);
    ok_ctx.set_index(scope, 0, k8.into());
    if let Some(s) = s_el {
        ok_ctx.set_index(scope, 1, s.into());
    }
    ok_ctx.set_index(scope, 2, doc.into());
    ok_ctx.set_index(scope, 3, flv.into());
    let on_ok = mk_fn(scope, cb_run_srcdoc_cb, "", 0, ok_ctx.into());

    let err_ctx = v8::Array::new(scope, 5);
    let k9 = v8::Integer::new(scope, 9);
    err_ctx.set_index(scope, 0, k9.into());
    if let Some(s) = s_el {
        err_ctx.set_index(scope, 1, s.into());
    }
    err_ctx.set_index(scope, 2, win.into());
    err_ctx.set_index(scope, 3, doc.into());
    err_ctx.set_index(scope, 4, flv.into());
    let on_err = mk_fn(scope, cb_run_srcdoc_cb, "", 1, err_ctx.into());
    call_method(scope, p_obj, "then", &[on_ok.into(), on_err.into()])
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn eval_in_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
    current_script: Local<'_, v8::Value>,
    code: &str,
    script_url: Option<&str>,
) {
    if !is_seq_live(scope, el, seq) || super::iframe_nav::is_sandboxed_no_scripts(scope, el) {
        return;
    }
    let prev_cs = get_prop(scope, doc, "_currentScript").unwrap_or_else(|| v8::null(scope).into());
    let prev_wa = get_prop(scope, doc, "_writeAnchor").unwrap_or_else(|| v8::null(scope).into());
    let saved_inc = super::iframe_nav::swap_incumbent_window(scope, global, win.into());
    set_prop(scope, doc, "_currentScript", current_script);
    set_prop(scope, doc, "_writeAnchor", current_script);
    if super::iframe_nav::is_same_origin_with_host(scope, global, el) {
        set_prop(scope, win, "frameElement", el.into());
    }
    let caught = {
        v8::tc_scope!(let tc, scope);
        let _ = super::iframe_win::exec_script_in_iframe_window(tc, global, win, code, script_url);
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            ex
        } else {
            None
        }
    };
    set_prop(scope, doc, "_currentScript", prev_cs);
    set_prop(scope, doc, "_writeAnchor", prev_wa);
    super::iframe_nav::restore_incumbent_window(scope, global, saved_inc);
    if let Some(e) = caught {
        isc::report_iframe_uncaught_error(scope, global, win, e);
    }
}

fn run_srcdoc_step(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rctx: Local<'_, v8::Array>,
) {
    // rctx: [0: kind, 1: slot, 2: el, 3: seq, 4: doc, 5: win, 6: base_str, 7: scripts_arr, 8: idx, 9: guard]
    let guard = idx_arr(scope, rctx, 9);
    let (Some(el), Some(seq), Some(doc), Some(win), Some(scripts)) = (
        idx_obj(scope, rctx, 2),
        rctx.get_index(scope, 3),
        idx_obj(scope, rctx, 4),
        idx_obj(scope, rctx, 5),
        idx_obj(scope, rctx, 7),
    ) else {
        end_srcdoc_inflight(scope, global, guard);
        return;
    };
    if !is_seq_live(scope, el, seq) {
        end_srcdoc_inflight(scope, global, guard);
        return;
    }
    if super::iframe_nav::is_sandboxed_no_scripts(scope, el) {
        finish_srcdoc_dcl(scope, global, el, seq, guard);
        return;
    }
    let slot = idx_i32(scope, rctx, 1).unwrap_or(-1);
    let base = idx_str_lossy(scope, rctx, 6).unwrap_or_default();
    let mut slen = prop_u32(scope, scripts, "length").unwrap_or(0);
    let mut idx = idx_u32(scope, rctx, 8).unwrap_or(0);

    let k_src = v8_str(scope, "src");

    while idx < slen {
        let cur_idx = idx;
        idx += 1;
        let iv = v8::Integer::new_from_unsigned(scope, idx);
        rctx.set_index(scope, 8, iv.into());
        let Some(s) = idx_obj(scope, scripts, cur_idx) else {
            continue;
        };
        if prop_bool(scope, s, "_ditingIframeScriptStarted")
            || isc::is_script_moved_from_prep_doc(scope, global, s, Some(doc))
        {
            continue;
        }
        let Some(is_mod) =
            super::iframe_scripts::classify_iframe_script(scope, global, doc, s, &base)
        else {
            continue;
        };
        set_prop_bool(scope, s, "_ditingIframeScriptStarted", true);
        isc::stamp_script_prep_doc(scope, global, s, Some(doc));
        let src_attr = call_method(scope, s, "getAttribute", &[k_src.into()])
            .filter(|v| v.boolean_value(scope))
            .map(|v| v8_str(scope, &v.to_rust_string_lossy(scope)));
        let Some(src_v) = src_attr else {
            let tc_str = get_prop(scope, s, "textContent")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if is_mod {
                let co_k = v8_str(scope, "crossorigin");
                let cred_inc = call_method(scope, s, "getAttribute", &[co_k.into()])
                    .filter(|v| v.is_string())
                    .is_some_and(|v| {
                        v.to_rust_string_lossy(scope)
                            .trim()
                            .eq_ignore_ascii_case("use-credentials")
                    });
                if let Some(mod_p) = eval_module_in_frame(
                    scope, global, slot, el, doc, win, seq, &base, &tc_str, None, cred_inc,
                ) {
                    if let Some(settled) =
                        attach_iframe_module_error_handler(scope, mod_p, win, doc, Some(s), false)
                            .and_then(as_obj)
                    {
                        let sctx = v8::Array::new(scope, 2);
                        let k1 = v8::Integer::new(scope, 1);
                        sctx.set_index(scope, 0, k1.into());
                        sctx.set_index(scope, 1, rctx.into());
                        let step_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, sctx.into());
                        if call_method(scope, settled, "then", &[step_fn.into()]).is_some() {
                            return;
                        }
                    }
                }
                continue;
            }
            eval_in_frame(scope, global, el, doc, win, seq, s.into(), &tc_str, None);
            if super::iframe_scripts::splice_pending_written_scripts(scope, doc, scripts, idx) {
                slen = prop_u32(scope, scripts, "length").unwrap_or(slen);
            }
            continue;
        };
        let abs = {
            v8::tc_scope!(let tc, scope);
            prop_fn(tc, global, "URL")
                .and_then(|u| {
                    let bv = v8_str(tc, &base);
                    u.new_instance(tc, &[src_v.into(), bv.into()])
                })
                .and_then(|u| get_prop(tc, u, "href"))
                .map(|v| v.to_rust_string_lossy(tc))
        };
        let Some(abs_s) = abs else {
            dispatch_script_event(scope, global, s, "error");
            continue;
        };
        let p_origin = {
            v8::tc_scope!(let tc, scope);
            prop_fn(tc, global, "URL")
                .and_then(|u| {
                    let bv = v8_str(tc, &base);
                    u.new_instance(tc, &[bv.into()])
                })
                .and_then(|u| get_prop(tc, u, "origin"))
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default()
        };
        if let Some(pctor) = prop_obj(scope, global, "Promise") {
            if let Some(p0) = call_method(scope, pctor, "resolve", &[]).and_then(as_obj) {
                let co_k = v8_str(scope, "crossorigin");
                let cred_inc = call_method(scope, s, "getAttribute", &[co_k.into()])
                    .filter(|v| v.is_string())
                    .is_some_and(|v| {
                        v.to_rust_string_lossy(scope)
                            .trim()
                            .eq_ignore_ascii_case("use-credentials")
                    });
                let fctx = v8::Array::new(scope, 6);
                let k2 = v8::Integer::new(scope, 2);
                let sv = v8::Integer::new(scope, slot);
                let av = v8_str(scope, &abs_s);
                let ov = v8_str(scope, &p_origin);
                let mode_v = v8_str(scope, if is_mod { "cors" } else { "no-cors" });
                let cred_v = v8_str(
                    scope,
                    if is_mod && !cred_inc {
                        "same-origin"
                    } else {
                        "include"
                    },
                );
                fctx.set_index(scope, 0, k2.into());
                fctx.set_index(scope, 1, sv.into());
                fctx.set_index(scope, 2, av.into());
                fctx.set_index(scope, 3, ov.into());
                fctx.set_index(scope, 4, mode_v.into());
                fctx.set_index(scope, 5, cred_v.into());
                let fetch_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, fctx.into());

                let rt_t0 = prop_obj(scope, win, "performance")
                    .or_else(|| prop_obj(scope, global, "performance"))
                    .and_then(|p| call_method(scope, p, "now", &[]))
                    .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
                let ectx = v8::Array::new(scope, 6);
                let k3 = v8::Integer::new(scope, 3);
                let mv = v8::Boolean::new(scope, is_mod);
                ectx.set_index(scope, 0, k3.into());
                ectx.set_index(scope, 1, rctx.into());
                ectx.set_index(scope, 2, s.into());
                ectx.set_index(scope, 3, mv.into());
                ectx.set_index(scope, 4, av.into());
                ectx.set_index(scope, 5, rt_t0);
                let eval_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 1, ectx.into());

                let nctx = v8::Array::new(scope, 3);
                let k4 = v8::Integer::new(scope, 4);
                nctx.set_index(scope, 0, k4.into());
                nctx.set_index(scope, 1, rctx.into());
                nctx.set_index(scope, 2, s.into());
                let noop_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, nctx.into());

                let sctx = v8::Array::new(scope, 2);
                let k1 = v8::Integer::new(scope, 1);
                sctx.set_index(scope, 0, k1.into());
                sctx.set_index(scope, 1, rctx.into());
                let step_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, sctx.into());

                if let Some(p1) =
                    call_method(scope, p0, "then", &[fetch_fn.into()]).and_then(as_obj)
                {
                    if let Some(p2) =
                        call_method(scope, p1, "then", &[eval_fn.into(), noop_fn.into()])
                            .and_then(as_obj)
                    {
                        let _ = call_method(scope, p2, "then", &[step_fn.into()]);
                    }
                }
            }
        }
        return;
    }
    let mut deferred = false;
    if let Some(st_fn) = prop_fn(scope, global, "setTimeout") {
        let fctx = v8::Array::new(scope, 4);
        let k0 = v8::Integer::new(scope, 0);
        fctx.set_index(scope, 0, k0.into());
        fctx.set_index(scope, 1, el.into());
        fctx.set_index(scope, 2, seq);
        if let Some(g) = guard {
            fctx.set_index(scope, 3, g.into());
        } else {
            fctx.set_index(scope, 3, v8::undefined(scope).into());
        }
        let fin_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, fctx.into());
        let z = v8::Integer::new(scope, 0);
        deferred = st_fn
            .call(scope, global.into(), &[fin_fn.into(), z.into()])
            .is_some();
    }
    if !deferred {
        finish_srcdoc_dcl(scope, global, el, seq, guard);
    }
}

webidl_cb!(pub(crate) fn cb_run_srcdoc_cb(scope, global, args, mut rv) -> Option<()> {
    // Entry point: _runSrcdocScripts(el, seq) carries Smi slot in data
    if args.data().is_int32() {
        let slot = args.data().int32_value(scope).unwrap_or(-1);
        let el = as_obj(args.get(0))?;
        let seq = args.get(1);
        let guard = begin_srcdoc_inflight(scope, global);
        let doc = prop_obj(scope, el, "_iframeDoc");
        let win = prop_obj(scope, el, "_iframeWin");
        let (Some(doc), Some(win)) = (doc, win) else {
            let mut scheduled = false;
            if let Some(pctor) = prop_obj(scope, global, "Promise") {
                if let Some(p) = call_method(scope, pctor, "resolve", &[]).and_then(as_obj) {
                    let fctx = v8::Array::new(scope, 4);
                    let k0 = v8::Integer::new(scope, 0);
                    fctx.set_index(scope, 0, k0.into());
                    fctx.set_index(scope, 1, el.into());
                    fctx.set_index(scope, 2, seq);
                    fctx.set_index(scope, 3, guard.into());
                    let f = mk_fn(scope, cb_run_srcdoc_cb, "", 0, fctx.into());
                    scheduled = call_method(scope, p, "then", &[f.into()]).is_some();
                }
            }
            if !scheduled {
                end_srcdoc_inflight(scope, global, Some(guard));
            }
            return None;
        };
        set_prop_str(scope, doc, "_readyState", "loading");
        let base = prop_str(scope, doc, "baseURI")
            .filter(|s| !s.is_empty() && s.contains("://"))
            .unwrap_or_else(|| {
                let doc_url = get_prop(scope, doc, "_url")
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if doc_url == "about:srcdoc" || doc_url == "about:blank" || !doc_url.contains("://")
                {
                    call_global(scope, global, "_docBase", &[])
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default()
                } else {
                    doc_url
                }
            });
        if let Some(root) = prop_obj(scope, doc, "_root") {
            v8::tc_scope!(let tc, scope);
            let mut roots_to_scan = vec![root];
            let mut r_idx = 0usize;
            let frame_sel = v8_str(tc, "iframe, frame");
            let all_sel = v8_str(tc, "*");
            while r_idx < roots_to_scan.len() && roots_to_scan.len() <= 64 {
                let cur_root = roots_to_scan[r_idx];
                r_idx += 1;
                if let Some(nested) =
                    call_method(tc, cur_root, "querySelectorAll", &[frame_sel.into()])
                        .and_then(as_obj)
                {
                    let nlen = prop_u32(tc, nested, "length").unwrap_or(0);
                    for i in 0..nlen {
                        if let Some(nf) = idx_obj(tc, nested, i) {
                            attach_frame_to(tc, global, slot, nf, win);
                        }
                    }
                }
                if let Some(all_els) =
                    call_method(tc, cur_root, "querySelectorAll", &[all_sel.into()])
                        .and_then(as_obj)
                {
                    let alen = prop_u32(tc, all_els, "length").unwrap_or(0);
                    for i in 0..alen {
                        if let Some(sr) = idx_obj(tc, all_els, i)
                            .and_then(|e| {
                                get_prop(tc, e, "_shadowRoot")
                                    .filter(|v| v.is_object() && !v.is_null())
                                    .or_else(|| {
                                        get_prop(tc, e, "shadowRoot")
                                            .filter(|v| v.is_object() && !v.is_null())
                                    })
                            })
                            .and_then(as_obj)
                        {
                            roots_to_scan.push(sr);
                        }
                    }
                }
            }
        }
        let raw_scripts: Local<v8::Value> = prop_obj(scope, doc, "_root")
            .and_then(|r| {
                let sel = v8_str(scope, "script");
                call_method(scope, r, "querySelectorAll", &[sel.into()])
            })
            .unwrap_or_else(|| v8::Array::new(scope, 0).into());
        let ordered = isc::order_iframe_scripts(scope, raw_scripts);
        for si in 0..ordered.length() {
            if let Some(so) = idx_obj(scope, ordered, si) {
                isc::stamp_script_prep_doc(scope, global, so, Some(doc));
            }
        }
        let scripts: Local<v8::Value> = ordered.into();

        let rctx = v8::Array::new(scope, 10);
        let k1 = v8::Integer::new(scope, 1);
        let sv = v8::Integer::new(scope, slot);
        let bv = v8_str(scope, &base);
        let z = v8::Integer::new(scope, 0);
        rctx.set_index(scope, 0, k1.into());
        rctx.set_index(scope, 1, sv.into());
        rctx.set_index(scope, 2, el.into());
        rctx.set_index(scope, 3, seq);
        rctx.set_index(scope, 4, doc.into());
        rctx.set_index(scope, 5, win.into());
        rctx.set_index(scope, 6, bv.into());
        rctx.set_index(scope, 7, scripts);
        rctx.set_index(scope, 8, z.into());
        rctx.set_index(scope, 9, guard.into());

        let sctx = v8::Array::new(scope, 2);
        sctx.set_index(scope, 0, k1.into());
        sctx.set_index(scope, 1, rctx.into());
        let step_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, sctx.into());
        let mut scheduled = false;
        if let Some(pctor) = prop_obj(scope, global, "Promise") {
            if let Some(p) = call_method(scope, pctor, "resolve", &[]).and_then(as_obj) {
                scheduled = call_method(scope, p, "then", &[step_fn.into()]).is_some();
            }
        }
        if !scheduled {
            end_srcdoc_inflight(scope, global, Some(guard));
        }
        return None;
    }

    let ctx = as_arr(args.data())?;
    let kind = idx_i32(scope, ctx, 0).unwrap_or(-1);
    match kind {
        // 0: finish()
        0 => {
            let guard = idx_arr(scope, ctx, 3);
            if let (Some(el), Some(seq)) = (idx_obj(scope, ctx, 1), ctx.get_index(scope, 2)) {
                finish_srcdoc_dcl(scope, global, el, seq, guard);
            } else {
                end_srcdoc_inflight(scope, global, guard);
            }
        }
        // 1: step()
        1 => {
            if let Some(rctx) = idx_arr(scope, ctx, 1) {
                run_srcdoc_step(scope, global, rctx);
            }
        }
        // 2: op_fetch_url(...)
        2 => {
            let slot = idx_i32(scope, ctx, 1).unwrap_or(-1);
            let (Some(abs), Some(orig)) = (ctx.get_index(scope, 2), ctx.get_index(scope, 3)) else {
                return None;
            };
            if let Some(ops) = ir_state(scope, global, slot)
                .and_then(|s| s.get_index(scope, 3))
                .and_then(as_obj)
            {
                let m = v8_str(scope, "GET");
                let h = v8_str(scope, "{}");
                let b = v8_str(scope, "");
                let mode = ctx
                    .get_index(scope, 4)
                    .filter(|v| v.is_string())
                    .unwrap_or_else(|| v8_str(scope, "no-cors").into());
                let cred = ctx
                    .get_index(scope, 5)
                    .filter(|v| v.is_string())
                    .unwrap_or_else(|| v8_str(scope, "include").into());
                let refp = v8_str(scope, "\0about:client");
                let mode_s = mode.to_rust_string_lossy(scope);
                let abs_s = abs.to_rust_string_lossy(scope);
                if let Some((sw_entry, cid)) =
                    crate::webidl::worker::service_worker_fetch::sw_entry_for_element_or_incumbent(
                        scope, global, None,
                    )
                {
                    if let Some(sw_p) =
                        crate::webidl::worker::service_worker_fetch::try_dispatch_sw_for_op_fetch(
                            scope, global, sw_entry, &abs_s, "GET", &mode_s, "script", false,
                            false, &cid,
                        )
                    {
                        rv.set(sw_p);
                        return None;
                    }
                }
                if let Some(res) = call_method(
                    scope,
                    ops,
                    "op_fetch_url",
                    &[
                        abs,
                        m.into(),
                        h.into(),
                        b.into(),
                        orig,
                        mode,
                        cred,
                        refp.into(),
                    ],
                ) {
                    rv.set(res);
                }
            }
        }
        // 3: parse fetched script body and evalInFrame
        3 => {
            let rctx = idx_arr(scope, ctx, 1)?;
            let s_el = idx_obj(scope, ctx, 2);
            let is_mod = idx_bool(scope, ctx, 3);
            let (Some(el), Some(seq), Some(doc), Some(win)) = (
                idx_obj(scope, rctx, 2),
                rctx.get_index(scope, 3),
                idx_obj(scope, rctx, 4),
                idx_obj(scope, rctx, 5),
            ) else {
                return None;
            };
            if !is_seq_live(scope, el, seq)
                || s_el.is_some_and(|s| {
                    isc::is_script_moved_from_prep_doc(scope, global, s, Some(doc))
                })
            {
                return None;
            }
            let abs_url = idx_str(scope, ctx, 4).unwrap_or_default();
            let rt_t0 = ctx
                .get_index(scope, 5)
                .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
            let slot = idx_i32(scope, rctx, 1).unwrap_or(-1);
            let parsed_opt = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0));
            if !abs_url.is_empty() && !abs_url.starts_with("data:") {
                let (tp, po, ph) =
                    crate::webidl::perf::perf_rt::owner_rt_context(scope, global, win);
                let opts = v8::Object::new(scope);
                crate::webidl::perf::perf_rt::apply_owner_rt_opts(scope, opts, tp, &po, &ph);
                let uv = v8_str(scope, &abs_url);
                let iv = v8_str(scope, "script");
                let pv: Local<v8::Value> = parsed_opt
                    .map(|p| p.into())
                    .unwrap_or_else(|| v8::null(scope).into());
                v8::tc_scope!(let tc, scope);
                let _ = call_global(
                    tc,
                    global,
                    "__recordFetchTiming",
                    &[rt_t0, uv.into(), iv.into(), pv, opts.into()],
                );
            }
            let fetched_pair = parsed_opt.and_then(|p| {
                let st = prop_i32(scope, p, "status").unwrap_or(0);
                if (200..=299).contains(&st) {
                    let body = prop_str(scope, p, "body")?;
                    let final_u = prop_str(scope, p, "url")
                        .filter(|u| !u.is_empty())
                        .unwrap_or_else(|| abs_url.clone());
                    let ct = super::iframe_module::extract_response_content_type(scope, p);
                    if is_mod && !super::iframe_module::is_iframe_js_mime(&ct) {
                        None
                    } else {
                        Some((body, final_u))
                    }
                } else {
                    None
                }
            });
            if let Some((body, final_u)) = fetched_pair {
                if is_mod {
                    let mod_url = if final_u.is_empty() {
                        idx_str_lossy(scope, rctx, 6).unwrap_or_default()
                    } else {
                        final_u
                    };
                    let co_k = v8_str(scope, "crossorigin");
                    let cred_inc = s_el
                        .and_then(|s| call_method(scope, s, "getAttribute", &[co_k.into()]))
                        .filter(|v| v.is_string())
                        .is_some_and(|v| {
                            v.to_rust_string_lossy(scope)
                                .trim()
                                .eq_ignore_ascii_case("use-credentials")
                        });
                    if let Some(mod_p) = eval_module_in_frame(
                        scope,
                        global,
                        slot,
                        el,
                        doc,
                        win,
                        seq,
                        &mod_url,
                        &body,
                        Some(&mod_url),
                        cred_inc,
                    ) {
                        rv_opt(&mut rv, attach_iframe_module_error_handler(scope, mod_p, win, doc, s_el, true));
                    } else if let Some(s) = s_el {
                        dispatch_script_event(scope, global, s, "load");
                    }
                } else {
                    let cs: Local<v8::Value> = match s_el {
                        Some(s) => s.into(),
                        None => v8::null(scope).into(),
                    };
                    let url_opt = (!final_u.is_empty()).then_some(final_u.as_str());
                    eval_in_frame(scope, global, el, doc, win, seq, cs, &body, url_opt);
                    if let Some(s) = s_el {
                        dispatch_script_event(scope, global, s, "load");
                    }
                }
            } else if let Some(s) = s_el {
                dispatch_script_event(scope, global, s, "error");
            }
        }
        // 4: fetch rejection -> dispatch 'error' on script element
        4 => {
            let rctx = idx_arr(scope, ctx, 1)?;
            let s_el = idx_obj(scope, ctx, 2)?;
            if let (Some(el), Some(seq)) = (idx_obj(scope, rctx, 2), rctx.get_index(scope, 3)) {
                if is_seq_live(scope, el, seq)
                    && !isc::is_script_moved_from_prep_doc(scope, global, s_el, None)
                {
                    dispatch_script_event(scope, global, s_el, "error");
                }
            }
        }
        // 8: iframe `<script type="module">` settled successfully -> fire 'load'
        8 => {
            let fire_load = idx_bool(scope, ctx, 3);
            let doc = idx_obj(scope, ctx, 2);
            if fire_load {
                if let Some(s) = idx_obj(scope, ctx, 1) {
                    if !isc::is_script_moved_from_prep_doc(scope, global, s, doc) {
                        dispatch_script_event(scope, global, s, "load");
                    }
                }
            }
        }
        // 9: iframe `<script type="module">` rejected -> report uncaught error on iframe window
        9 => {
            let err = args.get(0);
            let s_el = idx_obj(scope, ctx, 1);
            let win = idx_obj(scope, ctx, 2);
            let doc = idx_obj(scope, ctx, 3);
            let fire_load = idx_bool(scope, ctx, 4);
            if s_el.is_some_and(|s| isc::is_script_moved_from_prep_doc(scope, global, s, doc)) {
                return None;
            }
            let is_fetch_err = as_obj(err)
                .and_then(|o| get_prop(scope, o, "_ditingModuleFetchError"))
                .is_some_and(|v| v.boolean_value(scope));
            if is_fetch_err {
                if let Some(s) = s_el {
                    dispatch_script_event(scope, global, s, "error");
                }
                return None;
            }
            if let Some(w) = win {
                isc::report_iframe_uncaught_error(scope, global, w, err);
            }
            if fire_load {
                if let Some(s) = s_el {
                    dispatch_script_event(scope, global, s, "load");
                }
            }
        }
        // 10/11: dynamic iframe `<script src>` fetch resolved / failed
        10 | 11 => {
            super::iframe_scripts::handle_dyn_iframe_script_fetch(
                scope,
                global,
                ctx,
                args.get(0),
                kind == 11,
            );
        }
        // 12: iframe subresource load barrier tick
        12 => {
            if idx_bool(scope, ctx, 2) {
                return None;
            }
            let rem = idx_i32(scope, ctx, 1).unwrap_or(1) - 1;
            ctx.set_index(scope, 1, v8::Integer::new(scope, rem).into());
            if rem <= 0 {
                ctx.set_index(scope, 2, v8::Boolean::new(scope, true).into());
                let guard = idx_arr(scope, ctx, 5);
                if let (Some(el), Some(seq)) = (idx_obj(scope, ctx, 3), ctx.get_index(scope, 4)) {
                    finish_srcdoc_load(scope, global, el, seq, guard);
                } else {
                    end_srcdoc_inflight(scope, global, guard);
                }
            }
        }
        // 13: `<meta http-equiv="refresh">` scheduled navigation
        13 => {
            if let (Some(el), Some(win), Some(seq)) = (
                idx_obj(scope, ctx, 1),
                idx_obj(scope, ctx, 2),
                ctx.get_index(scope, 3),
            ) {
                if is_seq_live(scope, el, seq) {
                    let target = idx_str_lossy(scope, ctx, 4).unwrap_or_default();
                    if !target.is_empty() {
                        super::iframe_nav::frame_loc_navigate(
                            scope,
                            global,
                            win,
                            Some(el),
                            &target,
                        );
                    }
                }
            }
        }
        // 14: iframe subresource load barrier safety timeout
        14 => {
            if let Some(bctx) = idx_arr(scope, ctx, 1) {
                if !idx_bool(scope, bctx, 2) {
                    bctx.set_index(scope, 2, v8::Boolean::new(scope, true).into());
                    let guard = idx_arr(scope, bctx, 5);
                    if let (Some(el), Some(seq)) =
                        (idx_obj(scope, bctx, 3), bctx.get_index(scope, 4))
                    {
                        finish_srcdoc_load(scope, global, el, seq, guard);
                    } else {
                        end_srcdoc_inflight(scope, global, guard);
                    }
                }
            }
        }
        _ => {}
    }
});
