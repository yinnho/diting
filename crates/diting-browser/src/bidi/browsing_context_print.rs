//! W3C WebDriver BiDi `browsingContext.print` handler with `background`,
//! `shrinkToFit`, and child-frame (`<iframe>`) printing support.
//!
//! Lock discipline: `BidiHub` is NEVER held across `.await`.

use serde_json::Value;

use super::super::hub::BidiHub;
use super::Res;

#[cfg(not(all(feature = "screenshot", feature = "authoring")))]
pub(super) async fn handle_print(_: &BidiHub, _: &str, _: &Value) -> Res {
    Err(super::super::envelope::BidiError::unsupported_operation(
        "print requires screenshot and authoring features",
    ))
}

#[cfg(all(feature = "screenshot", feature = "authoring"))]
mod enabled {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde_json::{Value, json};

    use crate::session::{
        EmulateOp, PageOp, PrintToPdfError, SESSIONS, SessionCommand, close_session_and_wait,
        send_command,
    };

    use super::super::super::envelope::BidiError;
    use super::super::super::hub::{BidiEngineCancelGuard, BidiHub, resolve_context};
    use super::super::{
        MAX_SAFE_UINT, Res, bad_arg, eval_quick, js_json, no_frame, no_sess, opt_bool, opt_f64,
        opt_obj, opt_str, query_viewport, req_str_any,
    };

    /// Minimum print page dimension in centimetres (`1 pt = 2.54 / 72 cm`).
    const MIN_PRINT_PAGE_CM: f64 = 2.54 / 72.0;

    const NO_BG_STYLE_INJECT_JS: &str = "(function(){\
        var CSS='*,*::before,*::after{background-color:transparent!important;background-image:none!important}:root,html,body{background-color:white!important;background-image:none!important}';\
        function inject(doc){\
            if(!doc)return;\
            try{\
                if(doc.querySelector&&doc.querySelector('style[data-diting-bidi-print-nobg]'))return;\
                var st=doc.createElement('style');\
                st.setAttribute('data-diting-bidi-print-nobg','1');\
                st.textContent=CSS;\
                var host=doc.head||doc.documentElement||doc.body;\
                if(host)host.appendChild(st);\
            }catch(_){}\
        }\
        inject(document);\
        try{\
            var c=globalThis.__diting_cdp;\
            var fs=c&&typeof c.listFrames==='function'?c.listFrames():[];\
            for(var i=0;i<fs.length;i++){\
                var fe=c.findIframeById&&fs[i]&&fs[i].frameId?c.findIframeById(fs[i].frameId):null;\
                var h=fe&&c.iframeHandles?c.iframeHandles(fe,true):null;\
                if(h&&h.doc)inject(h.doc);\
            }\
        }catch(_){}\
        return true;\
    })()";

    const NO_BG_STYLE_REMOVE_JS: &str = "(function(){\
        function clear(doc){\
            if(!doc||!doc.querySelectorAll)return;\
            try{\
                var ls=doc.querySelectorAll('style[data-diting-bidi-print-nobg]');\
                for(var i=0;i<ls.length;i++)if(ls[i].parentNode)ls[i].parentNode.removeChild(ls[i]);\
            }catch(_){}\
        }\
        clear(document);\
        try{\
            var c=globalThis.__diting_cdp;\
            var fs=c&&typeof c.listFrames==='function'?c.listFrames():[];\
            for(var i=0;i<fs.length;i++){\
                var fe=c.findIframeById&&fs[i]&&fs[i].frameId?c.findIframeById(fs[i].frameId):null;\
                var h=fe&&c.iframeHandles?c.iframeHandles(fe,true):null;\
                if(h&&h.doc)clear(h.doc);\
            }\
        }catch(_){}\
        return true;\
    })()";

    const CONTENT_WIDTH_PROBE_JS: &str = "(function(){\
        var de=document.documentElement,b=document.body;\
        var w=Math.max(de?de.scrollWidth||0:0,b?b.scrollWidth||0:0);\
        var br=0;\
        try{if(b){var bcs=getComputedStyle(b);br=parseFloat(bcs&&bcs.marginRight)||0;}}catch(_){}\
        if(b&&b.children){\
            for(var i=0;i<b.children.length&&i<256;i++){\
                var r=b.children[i].getBoundingClientRect();\
                if(r&&isFinite(r.right)&&r.right+br>w)w=r.right+br;\
            }\
        }\
        return w;\
    })()";

    struct PrintParams {
        paper_w_in: f64,
        paper_h_in: f64,
        margin_top: f64,
        margin_bottom: f64,
        margin_left: f64,
        margin_right: f64,
        scale: f64,
        background: bool,
        shrink_to_fit: bool,
        page_ranges: String,
    }

    async fn compute_effective_scale(eng: &str, params: &PrintParams) -> f64 {
        if !params.shrink_to_fit {
            return params.scale;
        }
        let avail_w_px = (((params.paper_w_in - params.margin_left - params.margin_right)
            .max(1.0 / 72.0))
            * 96.0
            / params.scale)
            .clamp(1.0, 8192.0);
        let avail_h_px = (((params.paper_h_in - params.margin_top - params.margin_bottom)
            .max(1.0 / 72.0))
            * 96.0
            / params.scale)
            .clamp(1.0, 8192.0);
        let (orig_w, orig_h, orig_dpr) = query_viewport(eng).await;
        let _ = send_command(eng, |reply| SessionCommand::Emulate {
            op: EmulateOp::DeviceMetrics {
                width: avail_w_px as f32,
                height: avail_h_px as f32,
                mobile: false,
                ratio: 1.0,
                panel: None,
                orientation: None,
            },
            reply,
        })
        .await;
        let content_w = eval_quick(eng, CONTENT_WIDTH_PROBE_JS.into())
            .await
            .and_then(|v| v.as_f64())
            .filter(|w| w.is_finite() && *w > 0.0)
            .unwrap_or(0.0);
        let _ = send_command(eng, |reply| SessionCommand::Emulate {
            op: EmulateOp::DeviceMetrics {
                width: orig_w,
                height: orig_h,
                mobile: false,
                ratio: orig_dpr,
                panel: None,
                orientation: None,
            },
            reply,
        })
        .await;
        if content_w > avail_w_px + 0.5 {
            let factor = (avail_w_px / content_w).clamp(0.1, 1.0);
            (params.scale * factor).max(0.01)
        } else {
            params.scale
        }
    }

    async fn print_engine_session(eng: &str, params: &PrintParams) -> Result<Vec<u8>, BidiError> {
        let effective_scale = compute_effective_scale(eng, params).await;
        if !params.background {
            let _ = eval_quick(eng, NO_BG_STYLE_INJECT_JS.into()).await;
        }
        let cmd_res = send_command(eng, |reply| SessionCommand::PrintToPdf {
            paper_w_in: params.paper_w_in,
            paper_h_in: params.paper_h_in,
            margin_top: params.margin_top,
            margin_bottom: params.margin_bottom,
            margin_left: params.margin_left,
            margin_right: params.margin_right,
            scale: effective_scale,
            page_ranges: params.page_ranges.clone(),
            reply,
        })
        .await;
        if !params.background {
            let _ = eval_quick(eng, NO_BG_STYLE_REMOVE_JS.into()).await;
        }
        cmd_res
            .map_err(BidiError::from_session_err)?
            .map_err(|e| match e {
                PrintToPdfError::InvalidParams(m) | PrintToPdfError::Refused(m) => bad_arg(m),
                PrintToPdfError::Failed(m) => BidiError::unknown_error(m),
            })
    }

    /// Print a child `<iframe>` browsing context by extracting its live DOM
    /// snapshot into a short-lived engine tab sharing the same user context's
    /// network/cookie state, running `PrintToPdf`, and tearing it down.
    async fn print_child_frame(
        hub: &BidiHub,
        sid: &str,
        parent_eng: &str,
        user_context: &str,
        fid: &str,
        params: &PrintParams,
    ) -> Result<Vec<u8>, BidiError> {
        let fid_lit = js_json(&Value::String(fid.to_string()));
        let extract_js = format!(
            "(function(){{\
                var c=globalThis.__diting_cdp,f=c&&c.findIframeById&&c.findIframeById({fid_lit});\
                if(!f)return{{__err:1}};\
                var h=c.iframeHandles?c.iframeHandles(f,true):null,d=(h&&h.doc)||null;\
                if(!d){{try{{d=f.contentDocument;}}catch(_){{}}}}\
                if(!d)return{{__err:2}};\
                var html=d.documentElement?d.documentElement.outerHTML:(d.body?d.body.outerHTML:'');\
                var base=(d.baseURI||d.URL||'');\
                return{{html:String(html||''),base:String(base||'')}};\
            }})()"
        );
        let Some(info) = eval_quick(parent_eng, extract_js).await else {
            return Err(BidiError::unknown_error("failed to inspect child frame"));
        };
        if info.get("__err").and_then(Value::as_u64) == Some(1) {
            return Err(no_frame(fid));
        }
        let html = info
            .get("html")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let base_url = info
            .get("base")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let doc_html = if base_url.starts_with("http://") || base_url.starts_with("https://") {
            let escaped = base_url
                .replace('&', "&amp;")
                .replace('"', "&quot;")
                .replace('<', "&lt;");
            format!("<!doctype html><base href=\"{escaped}\">{html}")
        } else {
            format!("<!doctype html>{html}")
        };

        let ctx_net = {
            let guard = hub.lock().await;
            let session = guard.sessions.get(sid).ok_or_else(no_sess)?;
            let reg_key = session.user_contexts.get(user_context).ok_or_else(|| {
                BidiError::no_such_user_context(format!("unknown user context: {user_context}"))
            })?;
            let iso = guard.contexts_reg.get(reg_key).ok_or_else(|| {
                BidiError::no_such_user_context(format!(
                    "missing context registry entry: {user_context}"
                ))
            })?;
            let accept_insecure = session
                .extras
                .uc_accept_insecure
                .get(user_context)
                .copied()
                .unwrap_or(session.accept_insecure_certs);
            (
                iso.cookie_jar.clone(),
                iso.http_cache.clone(),
                iso.origin_ctx.clone(),
                iso.storage_partition.clone(),
                iso.proxy.clone(),
                iso.proxy_bypass_list.clone(),
                accept_insecure,
            )
        };

        let temp_eng = {
            let mut mgr = SESSIONS.lock().await;
            mgr.evict_expired();
            mgr.create_with_context(
                Some("about:blank"),
                Some(ctx_net.0),
                Some(ctx_net.1),
                Some(ctx_net.2),
                Some(ctx_net.3),
                ctx_net.4,
                ctx_net.5,
            )
        };
        let mut cancel_guard = BidiEngineCancelGuard::new(temp_eng.clone());
        if let Err(err) = send_command(&temp_eng, |reply| SessionCommand::InitialNavigation {
            reply,
        })
        .await
        {
            return Err(BidiError::from_session_err(err));
        }
        if ctx_net.6 {
            let _ = send_command(&temp_eng, |reply| SessionCommand::Page {
                op: PageOp::IgnoreCertErrors { ignore: true },
                reply,
            })
            .await;
        }
        let data_url = format!(
            "data:text/html;charset=utf-8;base64,{}",
            STANDARD.encode(doc_html.as_bytes())
        );
        let _ = send_command(&temp_eng, |reply| SessionCommand::NavigateCdp {
            url: data_url,
            park: false,
            reply,
        })
        .await;
        let pdf_res = print_engine_session(&temp_eng, params).await;
        if let Some(eng) = cancel_guard.disarm() {
            close_session_and_wait(&eng).await;
        }
        pdf_res
    }

    pub(super) async fn handle_print_impl(hub: &BidiHub, sid: &str, p: &Value) -> Res {
        let cid = req_str_any(p, "context")?;
        let background = opt_bool(p, "background")?.unwrap_or(false);
        let shrink_to_fit = opt_bool(p, "shrinkToFit")?.unwrap_or(true);
        let landscape = match opt_str(p, "orientation")? {
            None | Some("portrait") => false,
            Some("landscape") => true,
            Some(o) => return Err(bad_arg(format!("invalid orientation: {o}"))),
        };
        let scale = opt_f64(p, "scale")?.unwrap_or(1.0);
        if !scale.is_finite() || !(0.1..=2.0).contains(&scale) {
            return Err(bad_arg("scale must be in 0.1..=2.0"));
        }
        let cm = |obj: Option<&Value>, k: &str, def: f64, min_cm: f64| -> Result<f64, BidiError> {
            let n = obj.map_or(Ok(None), |o| opt_f64(o, k))?.unwrap_or(def);
            if !n.is_finite() || !(min_cm..=2540.0).contains(&n) {
                return Err(bad_arg(format!("invalid print '{k}'")));
            }
            Ok(n / 2.54)
        };
        let (m, pg) = (opt_obj(p, "margin")?, opt_obj(p, "page")?);
        let (mt, mb) = (cm(m, "top", 1.0, 0.0)?, cm(m, "bottom", 1.0, 0.0)?);
        let (ml, mr) = (cm(m, "left", 1.0, 0.0)?, cm(m, "right", 1.0, 0.0)?);
        let min_page = MIN_PRINT_PAGE_CM - 1e-9;
        let (pw, ph) = (
            cm(pg, "width", 21.59, min_page)?,
            cm(pg, "height", 27.94, min_page)?,
        );
        let page_ranges = match p.get("pageRanges") {
            None | Some(Value::Null) => String::new(),
            Some(Value::Array(arr)) => {
                let mut out = Vec::with_capacity(arr.len());
                for v in arr {
                    let s = v.as_str().map(str::to_string).or_else(|| {
                        v.as_u64()
                            .filter(|&n| (1..=MAX_SAFE_UINT).contains(&n))
                            .map(|n| n.to_string())
                    });
                    out.push(s.ok_or_else(|| bad_arg("invalid pageRanges entry"))?);
                }
                out.join(",")
            }
            _ => return Err(bad_arg("pageRanges must be array")),
        };
        let (paper_w_in, paper_h_in) = if landscape { (ph, pw) } else { (pw, ph) };
        let ctx = resolve_context(hub, sid, cid).await?;
        if mt + mb > paper_h_in + 1e-6 || ml + mr > paper_w_in + 1e-6 {
            return Err(BidiError::unsupported_operation(
                "margins exceed page dimensions",
            ));
        }
        let params = PrintParams {
            paper_w_in,
            paper_h_in,
            margin_top: mt,
            margin_bottom: mb,
            margin_left: ml,
            margin_right: mr,
            scale,
            background,
            shrink_to_fit,
            page_ranges,
        };
        let pdf = if let Some(ref fid) = ctx.frame_id {
            print_child_frame(
                hub,
                sid,
                &ctx.engine_session,
                &ctx.user_context,
                fid,
                &params,
            )
            .await?
        } else {
            print_engine_session(&ctx.engine_session, &params).await?
        };
        let b64 = tokio::task::spawn_blocking(move || STANDARD.encode(&pdf))
            .await
            .map_err(|e| BidiError::unknown_error(format!("PDF encode failed: {e}")))?;
        Ok(json!({ "data": b64 }))
    }
}

#[cfg(all(feature = "screenshot", feature = "authoring"))]
pub(super) async fn handle_print(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    enabled::handle_print_impl(hub, sid, p).await
}
