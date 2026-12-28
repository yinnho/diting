//! Native `srcdoc` / fetched `<iframe>` subdocument script runner
//! (`_runSrcdocScripts`, `eval_in_frame`, `finish_srcdoc`), split out of
//! `iframe_registry_d1l.rs`.

use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_bool, idx_i32, idx_obj, idx_str_lossy, idx_u32, priv_call,
    priv_get, priv_get_obj, priv_set, prop_arr, prop_bool, prop_fn, prop_i32, prop_obj, prop_str,
    prop_u32, set_prop_bool, set_prop_str,
};
use v8::{self, Local};

pub(crate) use super::iframe_runner_cb::cb_run_srcdoc_cb;
use super::iframe_scripts as isc;
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};

pub(crate) const PRIV_IFRAME_BACKING_PERF: &[u8] = b"diting#iframeBackingPerf";

/// Return the iframe's own backing `Performance` instance: the private
/// `PRIV_IFRAME_BACKING_PERF` slot (on cross-origin/sandboxed frames) or own
/// `win.performance` (on same-origin frames), never returning `top_global.performance`.
pub(crate) fn iframe_backing_perf<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let cur_g = scope.get_current_context().global(scope);
    let top_g = super::iframe_context::top_global_for_child_global(scope, cur_g).unwrap_or(cur_g);
    let top_perf = prop_obj(scope, top_g, "performance");
    let is_top_perf =
        |p: Local<'_, v8::Object>| top_perf.is_some_and(|tp| p.strict_equals(tp.into()));
    if let Some(p) = priv_get_obj(scope, win, PRIV_IFRAME_BACKING_PERF)
        && !is_top_perf(p)
    {
        return Some(p);
    }
    let pk = v8_str(scope, "performance");
    if win.has_own_property(scope, pk.into()) == Some(true)
        && let Some(p) = prop_obj(scope, win, "performance")
        && !is_top_perf(p)
    {
        return Some(p);
    }
    None
}

/// Ensure an iframe window owns a dedicated `Performance` backing object and
/// record its navigation URL (plus local-scheme timing for non-HTTP documents).
pub(crate) fn init_iframe_nav_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iwin: Local<'_, v8::Object>,
    url: &str,
) {
    let wperf = iframe_backing_perf(scope, iwin).or_else(|| {
        let p = crate::webidl::perf::perf_api::create_iframe_performance(scope, global)?;
        priv_set(scope, iwin, PRIV_IFRAME_BACKING_PERF, p.into());
        Some(p)
    });
    let Some(wperf) = wperf else {
        return;
    };
    let low = url.trim_start().to_ascii_lowercase();
    if low.starts_with("http://") || low.starts_with("https://") {
        let ps = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, wperf);
        set_prop_str(scope, ps, "_navUrl", url);
        return;
    }
    let now_ms = crate::webidl::core::v8_util::date_now(scope, global);
    let status = if low.starts_with("data:") || low.starts_with("blob:") {
        200
    } else {
        0
    };
    crate::webidl::perf::perf_entries::stamp_iframe_network_timing(
        scope,
        global,
        wperf,
        crate::webidl::perf::perf_entries::NavigationNetworkTiming {
            nav_start_epoch_ms: now_ms,
            fetch_elapsed_ms: 0.0,
            is_http: false,
            is_https: false,
            response_status: status,
            nav_type: "navigate",
            ..Default::default()
        },
        url,
    );
    if low.starts_with("about:blank") {
        for phase in ["interactive", "dcl-end", "complete", "load-end"] {
            crate::webidl::perf::perf_api::stamp_perf_lifecycle_timing(scope, global, wperf, phase);
        }
    }
}

/// Stamp measured HTTP/HTTPS fetch timing onto an iframe's own `Performance`
/// object (same-origin, cross-origin, or sandboxed).
#[allow(clippy::too_many_arguments)]
pub(crate) fn stamp_iframe_http_timing(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    fin_url: &str,
    t0: f64,
    status: i32,
    nav_flags: i32,
    parsed: Option<Local<'_, v8::Object>>,
    ct_essence: &str,
) {
    let Some(iwin) = prop_obj(scope, el, "_iframeWin") else {
        return;
    };
    let Some(wperf) = iframe_backing_perf(scope, iwin) else {
        return;
    };
    let (owner_perf, _, _) = crate::webidl::perf::perf_rt::owner_rt_context(scope, global, el);
    let t_now = owner_perf
        .or_else(|| prop_obj(scope, global, "performance"))
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(t0);
    let fetch_elapsed_ms = (t_now - t0).max(0.0);
    let now_wall = crate::webidl::core::v8_util::date_now(scope, global);
    let nav_start_epoch_ms = (now_wall - fetch_elapsed_ms).max(1.0);
    let read_opt_f64 = |sc: &mut v8::PinScope<'_, '_>, k: &str| -> Option<f64> {
        parsed
            .and_then(|p| get_prop(sc, p, k))
            .and_then(|v| v.number_value(sc))
            .filter(|n| n.is_finite() && *n >= 0.0)
    };
    let from_cache = parsed.is_some_and(|p| prop_bool(scope, p, "fromCache"));
    let redirect_count = parsed
        .and_then(|p| prop_u32(scope, p, "redirectCount"))
        .unwrap_or(0);
    let encoded_body_size = read_opt_f64(scope, "encodedBodySize")
        .map(|n| n as u64)
        .unwrap_or(0);
    let decoded_body_size = read_opt_f64(scope, "decodedBodySize")
        .map(|n| n as u64)
        .unwrap_or(encoded_body_size);
    let resp_start = read_opt_f64(scope, "finalResponseHeadersStartMs")
        .or_else(|| read_opt_f64(scope, "responseStartMs"));
    let redir_end = (redirect_count > 0)
        .then(|| read_opt_f64(scope, "redirectEndMs"))
        .flatten();
    let first_interim = read_opt_f64(scope, "firstInterimResponseStartMs").filter(|&n| n > 0.0);
    let next_hop_protocol = parsed
        .and_then(|p| prop_str(scope, p, "nextHopProtocol"))
        .unwrap_or_default();
    let content_encoding = parsed
        .and_then(|p| prop_str(scope, p, "contentEncoding"))
        .unwrap_or_default();
    let nav_type = if (nav_flags & 1) != 0 {
        "reload"
    } else if (nav_flags & 2) != 0 {
        "back_forward"
    } else {
        "navigate"
    };
    let low = fin_url.trim_start().to_ascii_lowercase();
    let is_http = low.starts_with("http://") || low.starts_with("https://");
    let is_https = low.starts_with("https://");
    let ct = if ct_essence.is_empty() {
        "text/html".to_string()
    } else {
        ct_essence.to_string()
    };
    crate::webidl::perf::perf_entries::stamp_iframe_network_timing(
        scope,
        global,
        wperf,
        crate::webidl::perf::perf_entries::NavigationNetworkTiming {
            nav_start_epoch_ms,
            fetch_elapsed_ms,
            is_http,
            is_https,
            from_cache,
            redirect_count,
            encoded_body_size,
            decoded_body_size,
            response_start_elapsed_ms: resp_start,
            redirect_end_elapsed_ms: redir_end,
            first_interim_elapsed_ms: first_interim,
            response_status: status.clamp(0, i32::from(u16::MAX)) as u16,
            nav_type,
            next_hop_protocol,
            content_type: ct,
            content_encoding,
        },
        fin_url,
    );
}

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

pub(super) fn begin_srcdoc_inflight<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    adj_inflight_iframes(scope, global, 1);
    let g = v8::Array::new(scope, 1);
    let t = v8::Boolean::new(scope, true);
    g.set_index(scope, 0, t.into());
    g
}

pub(super) fn end_srcdoc_inflight(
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

pub(crate) fn synthesize_image_doc_html(ct_essence: &str, fin_url: &str) -> Option<String> {
    if !ct_essence.starts_with("image/") || ct_essence.eq_ignore_ascii_case("image/svg+xml") {
        return None;
    }
    let esc = fin_url
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    Some(format!(
        "<!doctype html><html><head></head><body><img src=\"{esc}\" data-diting-img-doc=\"1\"></body></html>"
    ))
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
        && let Some(names) = hdrs.get_own_property_names(scope, Default::default())
    {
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
    (ct, cd, csp, xfo)
}

pub(crate) fn extract_iframe_reporting_headers(
    scope: &mut v8::PinScope<'_, '_>,
    parsed: Option<Local<'_, v8::Object>>,
) -> (String, String) {
    let mut rep_ep = String::new();
    let mut rep_to = String::new();
    if let Some(hdrs) = parsed.and_then(|p| prop_obj(scope, p, "headers"))
        && let Some(names) = hdrs.get_own_property_names(scope, Default::default())
    {
        for i in 0..names.length() {
            let Some(k) = names.get_index(scope, i) else {
                continue;
            };
            let ks = k.to_rust_string_lossy(scope);
            if ks.eq_ignore_ascii_case("reporting-endpoints") {
                rep_ep = hdrs
                    .get(scope, k)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
            } else if ks.eq_ignore_ascii_case("report-to") {
                rep_to = hdrs
                    .get(scope, k)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
            }
        }
    }
    (rep_ep, rep_to)
}

#[allow(clippy::too_many_arguments)] // Iframe fetch ResourceTiming/Content-Disposition handler taking V8 and fetch fields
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
                            if let Some(k) = names.get_index(scope, i)
                                && k.to_rust_string_lossy(scope)
                                    .eq_ignore_ascii_case("timing-allow-origin")
                            {
                                return h.get(scope, k).map(|v| v.to_rust_string_lossy(scope));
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
            diting_runtime::tc_reset_safe!(tc);
        }
        return 0;
    };
    let lk = v8_str(tc, "loading");
    let img_doc_k = v8_str(tc, "data-diting-img-doc");
    let len = prop_u32(tc, list, "length").unwrap_or(0);
    let mut booted = 0i32;
    for i in 0..len {
        let Some(img) = idx_obj(tc, list, i) else {
            continue;
        };
        if prop_bool(tc, img, "_ditingIframeImgBooted")
            || prop_bool(tc, img, "_ditingRtBooted")
            || call_method(tc, img, "hasAttribute", &[img_doc_k.into()])
                .is_some_and(|v| v.boolean_value(tc))
        {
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
        set_prop_bool(tc, img, "_ditingRtBooted", true);
        if let Some(cb) = barrier_cb {
            crate::webidl::html::htmlelem_img_win::set_img_barrier_cb(tc, img, cb);
            booted += 1;
        }
        crate::webidl::html::htmlelem_img_win::trigger_img_load(tc, global, img);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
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

pub(super) fn finish_srcdoc_load(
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
            if let Some(wperf) = iframe_backing_perf(scope, win) {
                crate::webidl::perf::perf_api::stamp_perf_lifecycle_timing(
                    scope, global, wperf, "complete",
                );
            }
            dispatch_frame_event(scope, ev_ctor, doc, "readystatechange", false);
            if get_prop(scope, win, "onload").is_none_or(|v| v.is_null_or_undefined())
                && !super::iframe_nav::is_sandboxed_no_scripts(scope, el)
            {
                let onload_k = v8_str(scope, "onload");
                if let Some(body) = prop_obj(scope, doc, "body")
                    && let Some(code) = call_method(scope, body, "getAttribute", &[onload_k.into()])
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .filter(|s| !s.trim().is_empty())
                    && crate::webidl::security::csp_report::check_iframe_script_attr_csp(
                        scope,
                        global,
                        doc,
                        Some(body),
                        &code,
                    )
                {
                    let nl = v8::null(scope);
                    eval_in_frame(scope, global, el, doc, win, seq, nl.into(), &code, None);
                }
            }
            if is_seq_live(scope, el, seq) {
                let win_et = super::iframe_proxy::event_target_for_iframe_win(scope, global, win);
                dispatch_frame_event(scope, ev_ctor, win_et, "load", false);
                if let Some(wperf) = iframe_backing_perf(scope, win) {
                    crate::webidl::perf::perf_api::stamp_perf_lifecycle_timing(
                        scope, global, wperf, "load-end",
                    );
                }
                if is_seq_live(scope, el, seq)
                    && !super::iframe_nav::is_sandboxed_no_scripts(scope, el)
                {
                    let ps_k = v8_str(scope, "onpageshow");
                    if let Some(body) = prop_obj(scope, doc, "body")
                        && let Some(code) = call_method(scope, body, "getAttribute", &[ps_k.into()])
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .filter(|s| !s.trim().is_empty())
                        && crate::webidl::security::csp_report::check_iframe_script_attr_csp(
                            scope,
                            global,
                            doc,
                            Some(body),
                            &code,
                        )
                    {
                        let nl = v8::null(scope);
                        eval_in_frame(scope, global, el, doc, win, seq, nl.into(), &code, None);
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
    crate::webidl::dom::webmcp_api::on_iframe_doc_ready(scope, global, el);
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
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let saved = super::iframe_nav::swap_incumbent_window(scope, global, undef);
            dispatch_frame_event(scope, ev_ctor, el, "load", false);
            super::iframe_nav::restore_incumbent_window(scope, global, saved);
        }
    }
}

pub(super) fn finish_srcdoc_dcl(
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
        if let Some(def_frames) = prop_arr(scope, doc, "_ditingDeferredNestedFrames") {
            let slot = prop_i32(scope, doc, "_ditingDeferredNestedSlot").unwrap_or(-1);
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            set_prop(scope, doc, "_ditingDeferredNestedFrames", undef);
            for i in 0..def_frames.length() {
                if let Some(nf) = idx_obj(scope, def_frames, i) {
                    super::iframe_registry::attach_frame_to(scope, global, slot, nf, win);
                }
            }
        }
        let saved_inc = super::iframe_nav::swap_incumbent_window(scope, global, win.into());
        set_prop_str(scope, doc, "_readyState", "interactive");
        if let Some(wperf) = iframe_backing_perf(scope, win) {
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
            if let Some(wperf) = iframe_backing_perf(scope, win) {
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
        // Barrier state: [0: kind=12, 1: remaining_i32, 2: done_bool, 3: el, 4: seq, 5: guard, 6: timer_id]
        let bctx = v8::Array::new(scope, 7);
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
        bctx.set_index(scope, 6, v8::undefined(scope).into());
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
                if let Some(tid) = st_fn.call(scope, global.into(), &[to_fn.into(), ms.into()]) {
                    bctx.set_index(scope, 6, tid);
                }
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

#[allow(clippy::too_many_arguments)] // Iframe document evaluation takes V8 scope, realm handles, URL, headers, and CSP state
pub(crate) fn eval_in_frame<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
    current_script: Local<'_, v8::Value>,
    code: &str,
    script_url: Option<&str>,
) -> Option<Local<'s, v8::Value>> {
    if !is_seq_live(scope, el, seq) || super::iframe_nav::is_sandboxed_no_scripts(scope, el) {
        return None;
    }
    let prev_cs = get_prop(scope, doc, "_currentScript").unwrap_or_else(|| v8::null(scope).into());
    let prev_wa = get_prop(scope, doc, "_writeAnchor").unwrap_or_else(|| v8::null(scope).into());
    let saved_inc = super::iframe_nav::swap_incumbent_window(scope, global, win.into());
    set_prop(scope, doc, "_currentScript", current_script);
    set_prop(scope, doc, "_writeAnchor", current_script);
    if super::iframe_nav::is_same_origin_with_host(scope, global, el) {
        set_prop(scope, win, "frameElement", el.into());
    }
    let host_opts = {
        let base_s = script_url
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| super::iframe_scripts::iframe_doc_base_url(scope, global, doc));
        let (nonce, credentials, referrer_policy) = if let Some(s_el) = as_obj(current_script) {
            let nk = v8_str(scope, "nonce");
            let ck = v8_str(scope, "crossorigin");
            let rk = v8_str(scope, "referrerpolicy");
            let n = call_method(scope, s_el, "getAttribute", &[nk.into()])
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let co = call_method(scope, s_el, "getAttribute", &[ck.into()])
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope));
            let rp = call_method(scope, s_el, "getAttribute", &[rk.into()])
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            (
                n,
                diting_runtime::modules::ScriptHostOptions::credentials_from_crossorigin(
                    co.as_deref(),
                ),
                rp,
            )
        } else {
            (String::new(), "same-origin".to_string(), String::new())
        };
        diting_runtime::modules::ScriptHostOptions {
            base_url: base_s,
            nonce,
            credentials,
            referrer_policy,
            opaque_base: false,
        }
    };
    let caught = {
        v8::tc_scope!(let tc, scope);
        let _ = super::iframe_proxy::exec_script_in_iframe_window_with_options(
            tc,
            global,
            win,
            code,
            script_url,
            Some(&host_opts),
        );
        if tc.has_caught() {
            let ex = tc.exception();
            diting_runtime::tc_reset_safe!(tc);
            ex
        } else {
            None
        }
    };
    let post_wa = get_prop(scope, doc, "_writeAnchor").filter(|v| !v.is_null_or_undefined());
    set_prop(scope, doc, "_currentScript", prev_cs);
    set_prop(scope, doc, "_writeAnchor", prev_wa);
    super::iframe_nav::restore_incumbent_window(scope, global, saved_inc);
    if let Some(e) = caught {
        isc::report_iframe_uncaught_error(scope, global, win, e);
    }
    post_wa
}

pub(super) fn exec_inline_srcdoc_script(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rctx: Local<'_, v8::Array>,
    s: Local<'_, v8::Object>,
    is_mod: bool,
) -> bool {
    let (Some(el), Some(seq), Some(doc), Some(win), Some(scripts)) = (
        idx_obj(scope, rctx, 2),
        rctx.get_index(scope, 3),
        idx_obj(scope, rctx, 4),
        idx_obj(scope, rctx, 5),
        idx_obj(scope, rctx, 7),
    ) else {
        return false;
    };
    let slot = idx_i32(scope, rctx, 1).unwrap_or(-1);
    let base = idx_str_lossy(scope, rctx, 6).unwrap_or_default();
    let idx = idx_u32(scope, rctx, 8).unwrap_or(0);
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
        ) && let Some(settled) =
            attach_iframe_module_error_handler(scope, mod_p, win, doc, Some(s), false)
                .and_then(as_obj)
        {
            let sctx = v8::Array::new(scope, 2);
            let k1 = v8::Integer::new(scope, 1);
            sctx.set_index(scope, 0, k1.into());
            sctx.set_index(scope, 1, rctx.into());
            let step_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, sctx.into());
            if call_method(scope, settled, "then", &[step_fn.into()]).is_some() {
                return true;
            }
        }
        return false;
    }
    eval_in_frame(scope, global, el, doc, win, seq, s.into(), &tc_str, None);
    let _ = super::iframe_scripts::splice_pending_written_scripts(scope, doc, scripts, idx);
    false
}

pub(super) fn run_srcdoc_step(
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
    let mut base = idx_str_lossy(scope, rctx, 6).unwrap_or_default();
    let mut slen = prop_u32(scope, scripts, "length").unwrap_or(0);
    let mut idx = idx_u32(scope, rctx, 8).unwrap_or(0);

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
        let live_base = isc::iframe_doc_base_url(scope, global, doc);
        if !live_base.is_empty() && live_base != base {
            base = live_base;
            let bv = v8_str(scope, &base);
            rctx.set_index(scope, 6, bv.into());
        }
        let Some(is_mod) =
            super::iframe_scripts::classify_iframe_script(scope, global, doc, s, &base)
        else {
            continue;
        };
        set_prop_bool(scope, s, "_ditingIframeScriptStarted", true);
        isc::stamp_script_prep_doc(scope, global, s, Some(doc));
        let (_, raw_src_opt) = isc::script_src_or_svg_href(scope, s);
        let src_attr = raw_src_opt
            .filter(|v| !v.is_empty())
            .map(|v| v8_str(scope, &v));
        let Some(src_v) = src_attr else {
            if let Some(wait_p) = super::iframe_runner_cb::wait_preceding_stylesheets_promise(
                scope, global, doc, s, is_mod,
            ) {
                let ictx = v8::Array::new(scope, 4);
                ictx.set_index(scope, 0, v8::Integer::new(scope, 15).into());
                ictx.set_index(scope, 1, rctx.into());
                ictx.set_index(scope, 2, s.into());
                ictx.set_index(scope, 3, v8::Boolean::new(scope, is_mod).into());
                let cont_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, ictx.into());
                if call_method(scope, wait_p, "then", &[cont_fn.into()]).is_some() {
                    return;
                }
            }
            if exec_inline_srcdoc_script(scope, global, rctx, s, is_mod) {
                return;
            }
            slen = prop_u32(scope, scripts, "length").unwrap_or(slen);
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
        if let Some(pctor) = prop_obj(scope, global, "Promise")
            && let Some(p0) = call_method(scope, pctor, "resolve", &[]).and_then(as_obj)
        {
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

            if let Some(p1) = call_method(scope, p0, "then", &[fetch_fn.into()]).and_then(as_obj)
                && let Some(p2) = call_method(scope, p1, "then", &[eval_fn.into(), noop_fn.into()])
                    .and_then(as_obj)
            {
                let _ = call_method(scope, p2, "then", &[step_fn.into()]);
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
