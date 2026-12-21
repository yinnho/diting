//! Native V8 paint-demanded CSS `background-image: url(...)` loader (Phase E3).
//!
//! Replaces the former `BG_LOAD_JS` (127L in `diting-browser/src/session/screenshot.rs`)
//! with direct V8 C++ API calls and native Rust callbacks.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use v8::Local;

use super::remote_eval::DEFAULT_AWAIT_BUDGET_MS;
use super::remote_inspect::attach_thenable_native;
use super::subresource_boot::{
    as_obj_or_parse_json, call_method, get_fn, get_obj, get_prop, get_str_opt, s_val, set_prop,
};
use super::JsRuntime;

const MAX_BG_URLS: usize = 32;
const MAX_BG_BYTES: usize = 2 * 1024 * 1024;
const MAX_BG_B64_BYTES: usize = 2_800_000;

/// Extract HTTP(S) URLs from a CSS `background-image` computed value string
/// matching `/url\(\s*(?:"([^"]+)"|'([^']+)'|([^)"'\s]+))\s*\)/gi`.
pub(crate) fn extract_css_bg_urls(bg: &str, base: Option<&url::Url>) -> Vec<String> {
    let mut out = Vec::new();
    if bg.is_empty() || bg == "none" {
        return out;
    }
    let bytes = bg.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    while i + 4 <= n {
        if bytes[i..i + 4].eq_ignore_ascii_case(b"url(") {
            i += 4;
            while i < n && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= n {
                break;
            }
            let raw = if bytes[i] == b'"' || bytes[i] == b'\'' {
                let q = bytes[i];
                i += 1;
                let start = i;
                while i < n && bytes[i] != q {
                    i += 1;
                }
                if i >= n {
                    break;
                }
                let s = &bg[start..i];
                i += 1;
                s
            } else {
                let start = i;
                while i < n
                    && bytes[i] != b')'
                    && bytes[i] != b'"'
                    && bytes[i] != b'\''
                    && !bytes[i].is_ascii_whitespace()
                {
                    i += 1;
                }
                &bg[start..i]
            };
            while i < n && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < n && bytes[i] == b')' {
                i += 1;
                let trimmed = raw.trim();
                if !trimmed.is_empty()
                    && !trimmed.starts_with("data:")
                    && !trimmed.starts_with("blob:")
                {
                    let resolved = match base {
                        Some(b) => b.join(trimmed).ok(),
                        None => url::Url::parse(trimmed).ok(),
                    };
                    if let Some(u) = resolved {
                        if matches!(u.scheme(), "http" | "https") {
                            out.push(u.into());
                        }
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

fn push_loaded_bg(
    scope: &mut v8::PinScope<'_, '_>,
    loaded: Local<'_, v8::Array>,
    url: Local<'_, v8::Value>,
    b64: Local<'_, v8::Value>,
) {
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, url);
    pair.set_index(scope, 1, b64);
    let idx = loaded.length();
    loaded.set_index(scope, idx, pair.into());
}

fn cb_bg_hdr_each(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, args, _rv| {
        let Ok(hdrs) = Local::<v8::Object>::try_from(args.data()) else {
            return;
        };
        let val = args.get(0);
        let key = args.get(1);
        let _ = hdrs.set(scope, key, val);
    });
}

fn start_bg_direct_fetch<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    abs_v: Local<'s, v8::Value>,
    origin_v: Local<'s, v8::Value>,
    loaded: Local<'s, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    let ops = diting_webidl::ops_obj(scope, global)?;
    let hdr_obj = v8::Object::new(scope);
    let rt_v = s_val(scope, "Image");
    let dest_v = s_val(scope, "image");
    set_prop(scope, hdr_obj, "__diting_resource_type", rt_v.into());
    set_prop(scope, hdr_obj, "Sec-Fetch-Dest", dest_v.into());
    let get_v = s_val(scope, "GET");
    let empty_v = s_val(scope, "");
    let mode_v = s_val(scope, "no-cors");
    let cred_v = s_val(scope, "same-origin");
    let ref_v = s_val(scope, "\0about:client");
    let p = call_method(
        scope,
        ops,
        "op_fetch_url",
        &[
            abs_v,
            get_v.into(),
            hdr_obj.into(),
            empty_v.into(),
            origin_v,
            mode_v.into(),
            cred_v.into(),
            ref_v.into(),
        ],
    )?;
    let p_obj = Local::<v8::Object>::try_from(p).ok()?;
    let data = v8::Array::new(scope, 2);
    data.set_index(scope, 0, abs_v);
    data.set_index(scope, 1, loaded.into());
    let on_ok = v8::Function::builder(cb_bg_direct_done)
        .data(data.into())
        .build(scope)?;
    let on_err = v8::Function::builder(cb_bg_noop).build(scope)?;
    call_method(scope, p_obj, "then", &[on_ok.into(), on_err.into()])
}

fn cb_bg_noop(
    _scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
}

fn cb_bg_direct_done(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, cb_bg_direct_done_inner);
}

fn cb_bg_direct_done_inner(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(abs_v) = data.get_index(scope, 0) else {
        return;
    };
    let Some(loaded) = data
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(parsed) = as_obj_or_parse_json(scope, args.get(0)) else {
        return;
    };
    let status = get_prop(scope, parsed, "status")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if status != 200 {
        return;
    }
    if let Some(b64_v) = get_prop(scope, parsed, "bodyBase64") {
        if let Ok(b64_s) = Local::<v8::String>::try_from(b64_v) {
            let len = b64_s.utf8_length(scope);
            if len > 0 && len <= MAX_BG_B64_BYTES {
                push_loaded_bg(scope, loaded, abs_v, b64_s.into());
            }
        }
    }
}

// data = [abs, origin, loaded, swResp]
fn cb_bg_sw_ab_done(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, cb_bg_sw_ab_done_inner);
}

fn cb_bg_sw_ab_done_inner(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(abs_v) = data.get_index(scope, 0) else {
        return;
    };
    let Some(origin_v) = data.get_index(scope, 1) else {
        return;
    };
    let Some(loaded) = data
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(sw_resp) = data
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ab_val = args.get(0);
    let bytes: Vec<u8> = if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(ab_val) {
        let len = ab.byte_length();
        if len > MAX_BG_BYTES {
            return;
        }
        let mut buf = vec![0u8; len];
        if len > 0 {
            if let Some(u8a) = v8::Uint8Array::new(scope, ab, 0, len) {
                u8a.copy_contents(&mut buf);
            }
        }
        buf
    } else if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(ab_val) {
        let len = view.byte_length();
        if len > MAX_BG_BYTES {
            return;
        }
        let mut buf = vec![0u8; len];
        if len > 0 {
            view.copy_contents(&mut buf);
        }
        buf
    } else {
        return;
    };
    let sw_b64 = BASE64.encode(&bytes);
    let sw_b64_v = s_val(scope, &sw_b64);
    let status = get_prop(scope, sw_resp, "status")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let rec_status = if status == 0 { 200 } else { status };
    let sw_hdrs = v8::Object::new(scope);
    if let Some(hdr_obj) = get_obj(scope, sw_resp, "headers") {
        if let Some(each_cb) = v8::Function::builder(cb_bg_hdr_each)
            .data(sw_hdrs.into())
            .build(scope)
        {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, hdr_obj, "forEach", &[each_cb.into()]);
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
    if status == 200 && !sw_b64.is_empty() {
        push_loaded_bg(scope, loaded, abs_v, sw_b64_v.into());
    }
    let global = scope.get_current_context().global(scope);
    if let Some(ops) = diting_webidl::ops_obj(scope, global) {
        let meta = v8::Object::new(scope);
        let rt_v = s_val(scope, "Image");
        let st_v = v8::Integer::new(scope, rec_status);
        set_prop(scope, meta, "__diting_resource_type", rt_v.into());
        set_prop(scope, meta, "__diting_sw_status", st_v.into());
        set_prop(scope, meta, "__diting_sw_headers", sw_hdrs.into());
        let meth_v = s_val(scope, "__DITING_SW_RECORD");
        let mode_v = s_val(scope, "no-cors");
        let cred_v = s_val(scope, "same-origin");
        let ref_v = s_val(scope, "\0about:client");
        if let Some(p) = call_method(
            scope,
            ops,
            "op_fetch_url",
            &[
                abs_v,
                meth_v.into(),
                meta.into(),
                sw_b64_v.into(),
                origin_v,
                mode_v.into(),
                cred_v.into(),
                ref_v.into(),
            ],
        ) {
            rv.set(p);
        }
    }
}

// data = [abs, origin, loaded]
fn cb_bg_sw_ok(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, cb_bg_sw_ok_inner);
}

fn cb_bg_sw_ok_inner(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(abs_v) = data.get_index(scope, 0) else {
        return;
    };
    let Some(origin_v) = data.get_index(scope, 1) else {
        return;
    };
    let Some(loaded) = data
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let sw_resp_val = args.get(0);
    if sw_resp_val.is_null_or_undefined() {
        if let Some(p) = start_bg_direct_fetch(scope, global, abs_v, origin_v, loaded) {
            rv.set(p);
        }
        return;
    }
    let Ok(sw_resp) = Local::<v8::Object>::try_from(sw_resp_val) else {
        return;
    };
    if let Some(ab_p) = call_method(scope, sw_resp, "arrayBuffer", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let next_data = v8::Array::new(scope, 4);
        next_data.set_index(scope, 0, abs_v);
        next_data.set_index(scope, 1, origin_v);
        next_data.set_index(scope, 2, loaded.into());
        next_data.set_index(scope, 3, sw_resp.into());
        if let (Some(on_ab), Some(on_err)) = (
            v8::Function::builder(cb_bg_sw_ab_done)
                .data(next_data.into())
                .build(scope),
            v8::Function::builder(cb_bg_sw_fail)
                .data(data.into())
                .build(scope),
        ) {
            if let Some(p) = call_method(scope, ab_p, "then", &[on_ab.into(), on_err.into()]) {
                rv.set(p);
            }
        }
    }
}

fn cb_bg_sw_fail(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, cb_bg_sw_fail_inner);
}

fn cb_bg_sw_fail_inner(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(abs_v) = data.get_index(scope, 0) else {
        return;
    };
    let Some(origin_v) = data.get_index(scope, 1) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(ops) = diting_webidl::ops_obj(scope, global) {
        let meta = v8::Object::new(scope);
        let rt_v = s_val(scope, "Image");
        set_prop(scope, meta, "__diting_resource_type", rt_v.into());
        let meth_v = s_val(scope, "__DITING_SW_FAIL");
        let empty_v = s_val(scope, "");
        let mode_v = s_val(scope, "no-cors");
        let cred_v = s_val(scope, "same-origin");
        let ref_v = s_val(scope, "\0about:client");
        if let Some(p) = call_method(
            scope,
            ops,
            "op_fetch_url",
            &[
                abs_v,
                meth_v.into(),
                meta.into(),
                empty_v.into(),
                origin_v,
                mode_v.into(),
                cred_v.into(),
                ref_v.into(),
            ],
        ) {
            rv.set(p);
        }
    }
}

impl JsRuntime {
    /// Demand paint-triggered CSS `background-image: url(...)` resources natively
    /// through the page's JS realm (honoring active Service Worker `FetchEvent`,
    /// CDP `Fetch.enable`, `Network.setExtraHTTPHeaders`, `Network.setBlockedURLs`,
    /// offline mode, and `Network.getResponseBody`), returning decoded
    /// `(url, bytes)` pairs and the root element's background URL if present.
    pub async fn demand_css_bg_images(&mut self) -> (Vec<(String, Vec<u8>)>, Option<String>) {
        self.recover_heap_limit();
        // Sync pass: inspect computed styles to collect rootBgUrl and new bgUrls.
        let (root_bg_url, bg_urls, origin) = self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return (None, Vec::new(), String::new());
            };
            let loc = get_obj(tc, global, "location");
            let base_str = get_str_opt(tc, doc, "baseURI")
                .filter(|s| !s.is_empty())
                .or_else(|| loc.and_then(|l| get_str_opt(tc, l, "href")))
                .unwrap_or_else(|| "about:blank".to_string());
            let base = url::Url::parse(&base_str).ok();
            let origin = loc
                .and_then(|l| get_str_opt(tc, l, "origin"))
                .filter(|o| !o.is_empty() && o != "null")
                .unwrap_or_default();
            let Some(gcs) = get_fn(tc, global, "getComputedStyle") else {
                return (None, Vec::new(), origin);
            };

            let mut root_bg_url: Option<String> = None;
            for key in ["documentElement", "body"] {
                if root_bg_url.is_some() {
                    break;
                }
                if let Some(el) = get_obj(tc, doc, key) {
                    if let Some(cs) = gcs
                        .call(tc, global.into(), &[el.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if let Some(bg) = get_str_opt(tc, cs, "backgroundImage") {
                            root_bg_url =
                                extract_css_bg_urls(&bg, base.as_ref()).into_iter().next();
                        }
                    }
                    if tc.has_caught() {
                        tc.reset();
                    }
                }
            }

            let mut bg_urls: Vec<String> = Vec::new();
            let star_v = s_val(tc, "*");
            if let Some(els) = call_method(tc, doc, "querySelectorAll", &[star_v.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(tc, els, "length")
                    .and_then(|v| v.uint32_value(tc))
                    .unwrap_or(0);
                for i in 0..len {
                    if bg_urls.len() >= MAX_BG_URLS {
                        break;
                    }
                    let Some(el) = els
                        .get_index(tc, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        continue;
                    };
                    let cs_opt = gcs
                        .call(tc, global.into(), &[el.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    if tc.has_caught() {
                        tc.reset();
                        continue;
                    }
                    let Some(cs) = cs_opt else {
                        continue;
                    };
                    if let Some(bg) = get_str_opt(tc, cs, "backgroundImage") {
                        const MAX_CSS_BG_SEEN: usize = 4096;
                        for abs in extract_css_bg_urls(&bg, base.as_ref()) {
                            if bg_urls.len() >= MAX_BG_URLS {
                                break;
                            }
                            if self.css_bg_seen.contains(&abs)
                                || self.css_bg_seen.len() >= MAX_CSS_BG_SEEN
                            {
                                continue;
                            }
                            self.css_bg_seen.insert(abs.clone());
                            bg_urls.push(abs);
                        }
                    }
                }
            }
            if tc.has_caught() {
                tc.reset();
            }
            (root_bg_url, bg_urls, origin)
        });

        if bg_urls.is_empty() {
            return (Vec::new(), root_bg_url);
        }

        // Kick off native Promise.all for each bg URL through SW + op_fetch_url.
        let started: Option<(v8::Global<v8::Array>, v8::Global<v8::Array>)> =
            self.runtime.with_scope(|scope| {
                v8::tc_scope!(let tc, scope);
                let global = tc.get_current_context().global(tc);
                let promise_ctor = get_obj(tc, global, "Promise")?;
                let fetch_fn = get_fn(tc, global, "fetch");
                let origin_v: Local<v8::Value> = s_val(tc, &origin).into();
                let loaded = v8::Array::new(tc, 0);
                let promises = v8::Array::new(tc, bg_urls.len() as i32);

                for (idx, abs) in bg_urls.iter().enumerate() {
                    let abs_v: Local<v8::Value> = s_val(tc, abs).into();
                    let item_p = if let Some(ff) = fetch_fn {
                        let init = v8::Object::new(tc);
                        let tv = v8::Boolean::new(tc, true);
                        let mv = s_val(tc, "no-cors");
                        let cv = s_val(tc, "same-origin");
                        set_prop(tc, init, "__diting_sw_only", tv.into());
                        set_prop(tc, init, "mode", mv.into());
                        set_prop(tc, init, "credentials", cv.into());
                        let sw_p = ff
                            .call(tc, global.into(), &[abs_v, init.into()])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                        if tc.has_caught() {
                            tc.reset();
                        }
                        if let Some(sw_p) = sw_p {
                            let data = v8::Array::new(tc, 3);
                            data.set_index(tc, 0, abs_v);
                            data.set_index(tc, 1, origin_v);
                            data.set_index(tc, 2, loaded.into());
                            if let (Some(on_ok), Some(on_err)) = (
                                v8::Function::builder(cb_bg_sw_ok)
                                    .data(data.into())
                                    .build(tc),
                                v8::Function::builder(cb_bg_sw_fail)
                                    .data(data.into())
                                    .build(tc),
                            ) {
                                call_method(tc, sw_p, "then", &[on_ok.into(), on_err.into()])
                            } else {
                                None
                            }
                        } else {
                            start_bg_direct_fetch(tc, global, abs_v, origin_v, loaded)
                        }
                    } else {
                        start_bg_direct_fetch(tc, global, abs_v, origin_v, loaded)
                    };
                    let slot = item_p.unwrap_or_else(|| v8::undefined(tc).into());
                    promises.set_index(tc, idx as u32, slot);
                }

                let all_p = call_method(tc, promise_ctor, "all", &[promises.into()])?;
                if tc.has_caught() {
                    tc.reset();
                    return None;
                }
                let box_arr = match attach_thenable_native(tc, all_p) {
                    Ok(Some(b)) => b,
                    _ => return None,
                };
                Some((box_arr, v8::Global::new(tc, loaded)))
            });

        let Some((box_arr, loaded_global)) = started else {
            return (Vec::new(), root_bg_url);
        };

        let _ = self
            .resolve_promises_until(
                |rt| {
                    rt.runtime.with_scope(|s| {
                        let arr = Local::new(s, &box_arr);
                        arr.get_index(s, 0)
                            .and_then(|v| v.int32_value(s))
                            .unwrap_or(0)
                            != 0
                    })
                },
                DEFAULT_AWAIT_BUDGET_MS,
            )
            .await;

        let decoded = self.runtime.with_scope(|scope| {
            let loaded = Local::new(scope, &loaded_global);
            let count = (loaded.length() as usize).min(MAX_BG_URLS);
            let mut out = Vec::with_capacity(count);
            for i in 0..count {
                let Some(pair) = loaded
                    .get_index(scope, i as u32)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                else {
                    continue;
                };
                let Some(u) = pair
                    .get_index(scope, 0)
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                else {
                    continue;
                };
                let Some(b64) = pair
                    .get_index(scope, 1)
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                else {
                    continue;
                };
                if b64.len() > (MAX_BG_BYTES / 3 + 2) * 4 {
                    continue;
                }
                if let Ok(bytes) = BASE64.decode(&b64) {
                    if !bytes.is_empty() && bytes.len() <= MAX_BG_BYTES {
                        out.push((u, bytes));
                    }
                }
            }
            out
        });

        (decoded, root_bg_url)
    }

    /// Scan live computed styles for used `font-family` names and unseen CSS
    /// `background-image: url(...)` URLs, load matching unloaded `document.fonts`
    /// faces natively via V8 APIs, and return the newly discovered background URLs.
    pub async fn probe_and_load_demanded_fonts_and_bg_urls(&mut self) -> Vec<String> {
        self.recover_heap_limit();
        let (bg_urls, pending_box) = self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return (Vec::new(), None);
            };
            let loc = get_obj(tc, global, "location");
            let base_str = get_str_opt(tc, doc, "baseURI")
                .filter(|s| !s.is_empty())
                .or_else(|| loc.and_then(|l| get_str_opt(tc, l, "href")))
                .unwrap_or_else(|| "about:blank".to_string());
            let base = url::Url::parse(&base_str).ok();
            let gcs = get_fn(tc, global, "getComputedStyle");

            let mut used_families: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut bg_urls: Vec<String> = Vec::new();
            let star_v = s_val(tc, "*");
            if let (Some(gcs), Some(els)) = (
                gcs,
                call_method(tc, doc, "querySelectorAll", &[star_v.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) {
                let len = get_prop(tc, els, "length")
                    .and_then(|v| v.uint32_value(tc))
                    .unwrap_or(0);
                for i in 0..len {
                    let Some(el) = els
                        .get_index(tc, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        continue;
                    };
                    let cs_opt = gcs
                        .call(tc, global.into(), &[el.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    if tc.has_caught() {
                        tc.reset();
                        continue;
                    }
                    let Some(cs) = cs_opt else {
                        continue;
                    };
                    if let Some(ff) = get_str_opt(tc, cs, "fontFamily") {
                        for part in ff.split(',') {
                            let name = part
                                .trim()
                                .trim_matches(|c| c == '\'' || c == '"')
                                .to_ascii_lowercase();
                            if !name.is_empty() {
                                used_families.insert(name);
                            }
                        }
                    }
                    if let Some(bg) = get_str_opt(tc, cs, "backgroundImage") {
                        const MAX_CSS_BG_SEEN: usize = 4096;
                        for abs in extract_css_bg_urls(&bg, base.as_ref()) {
                            if self.css_bg_seen.contains(&abs)
                                || self.css_bg_seen.len() >= MAX_CSS_BG_SEEN
                            {
                                continue;
                            }
                            self.css_bg_seen.insert(abs.clone());
                            bg_urls.push(abs);
                        }
                    }
                }
            }

            let mut pending_box: Option<v8::Global<v8::Array>> = None;
            if !used_families.is_empty() {
                if let (Some(fonts), Some(arr_ctor), Some(promise_ctor)) = (
                    get_obj(tc, doc, "fonts"),
                    get_obj(tc, global, "Array"),
                    get_obj(tc, global, "Promise"),
                ) {
                    if let Some(face_arr) = call_method(tc, arr_ctor, "from", &[fonts.into()])
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        let loads = v8::Array::new(tc, 0);
                        let mut load_count = 0u32;
                        for i in 0..face_arr.length() {
                            let Some(face) = face_arr
                                .get_index(tc, i)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            else {
                                continue;
                            };
                            let status = get_str_opt(tc, face, "status").unwrap_or_default();
                            if status != "unloaded" {
                                continue;
                            }
                            let fam = get_str_opt(tc, face, "family")
                                .unwrap_or_default()
                                .trim()
                                .trim_matches(|c| c == '\'' || c == '"')
                                .to_ascii_lowercase();
                            if !fam.is_empty() && used_families.contains(&fam) {
                                if let Some(p) = call_method(tc, face, "load", &[]) {
                                    loads.set_index(tc, load_count, p);
                                    load_count += 1;
                                }
                                if tc.has_caught() {
                                    tc.reset();
                                }
                            }
                        }
                        if load_count > 0 {
                            if let Some(all_p) =
                                call_method(tc, promise_ctor, "allSettled", &[loads.into()])
                            {
                                if let Ok(Some(box_arr)) = attach_thenable_native(tc, all_p) {
                                    pending_box = Some(box_arr);
                                }
                            }
                        }
                    }
                }
            }
            if tc.has_caught() {
                tc.reset();
            }
            (bg_urls, pending_box)
        });

        if let Some(box_arr) = pending_box {
            let _ = self
                .resolve_promises_until(
                    |rt| {
                        rt.runtime.with_scope(|s| {
                            let arr = Local::new(s, &box_arr);
                            arr.get_index(s, 0)
                                .and_then(|v| v.int32_value(s))
                                .unwrap_or(0)
                                != 0
                        })
                    },
                    DEFAULT_AWAIT_BUDGET_MS,
                )
                .await;
        }
        bg_urls
    }
}
