//! Read/export/diagnostic command handlers for [`SessionActor`]: eval,
//! storage, console, dialog, cookies, HAR, screenshot, wait, challenges,
//! and verdict. Split out of `actor.rs`.

use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::super::super::record::RecordedAction;
use super::super::super::state::{ConsoleFilter, SessionError, drain_console_publish};
use super::SessionActor;

impl SessionActor {
    async fn drain_pending_navigation(&mut self) {
        if self.page.inner.has_pending_navigation() || self.page.inner.has_pending_history_jump() {
            self.follow_page_navigation().await;
        }
    }

    pub(super) async fn on_eval(
        &mut self,
        script: String,
        timeout_ms: Option<u64>,
        privileged: bool,
        reply: oneshot::Sender<Result<Value, SessionError>>,
    ) {
        // Wait for any already-queued JS/form navigation (e.g. an async
        // login submit that assigned `location.href` right before this eval)
        // so the script runs against the landed document rather than an
        // unloading split-brain page.
        self.drain_pending_navigation().await;
        let outcome = {
            let Self {
                page,
                recorder,
                last_nav_error,
                ..
            } = self;
            // A healthy blank page whose realm was deferred materializes on
            // this first JS touch; a failed navigation still has no runtime
            // and reports #80 below.
            page.inner.materialize_deferred_realm();
            let outcome = if !page.inner.has_js() {
                // #80: without a JS runtime every eval would
                // silently answer null (only document.title /
                // URL are stub-served) — a navigation that
                // "succeeded" into an error page leaves the
                // page runtime-less. Say it instead of null.
                Err(format!(
                    "page has no JS runtime — the last navigation did not \
                                         complete{}; navigate again",
                    last_nav_error
                        .as_deref()
                        .map(|nav| format!(" ({})", nav))
                        .unwrap_or_default()
                ))
            } else if privileged {
                page.evaluate_async_checked_privileged(&script, timeout_ms)
                    .await
            } else {
                page.evaluate_async_checked(&script, timeout_ms).await
            };
            // A null result on the post-failure fallback page
            // (about:blank after a failed goto) reads as
            // "page is broken"; the navigation error is the
            // actionable truth, so surface it (#80). Real
            // values pass through untouched — the fallback
            // page is alive and the script genuinely ran.
            let outcome = match outcome {
                Ok(v) if v.is_null() && last_nav_error.is_some() => Err(format!(
                    "{} — the last navigation did not complete, \
                                         the session is on the fallback page; navigate again",
                    last_nav_error.as_deref().unwrap_or_default()
                )),
                other => other,
            };
            recorder.push(RecordedAction::Eval { script });
            outcome
        };
        // Drain any JS-initiated navigation the script started
        // (location.href / form submit) so the session's current URL,
        // cookies, element_map, and live_url move with it before replying.
        self.follow_page_navigation().await;
        let _ = reply.send(outcome.map_err(SessionError::Eval));
    }

    pub(super) fn sync_live_url(&self) {
        self.nav_shared.set_live_url(&self.page.url());
    }

    pub(super) fn sync_live_url_after_v8(&mut self) {
        self.sync_live_url();
    }

    pub(super) async fn on_url(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        self.drain_pending_navigation().await;
        self.sync_live_url();
        let _ = reply.send(Ok(self.page.url()));
    }

    pub(super) async fn on_storage(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        self.drain_pending_navigation().await;
        let Self { page, .. } = self;
        let (ls, ss) = page.inner.snapshot_web_storage();
        let payload = serde_json::json!({
            "url": page.url(),
            "local_storage": ls,
            "session_storage": ss,
        });
        let _ = reply.send(Ok(payload.to_string()));
    }

    pub(super) fn on_login_snapshot(
        &mut self,
        reply: oneshot::Sender<Result<super::super::super::commands::LoginSnapshotData, String>>,
    ) {
        let Self { page, .. } = self;
        let url = page.url();
        let cookies_v2 = page.context.cookie_jar.get_all_cookies();
        let cookies = cookies_v2
            .iter()
            .map(diting::diting_net::cookies::CookieInfo::to_set_cookie_line)
            .collect();
        let (local_storage, session_storage) = page.inner.snapshot_web_storage();
        let viewport = page.viewport_override();
        let (accept, dialog_prompt_text) = page.inner.dialog_policy();
        let dialog_policy = if accept { "accept" } else { "dismiss" }.to_string();
        let _ = reply.send(Ok(super::super::super::commands::LoginSnapshotData {
            url,
            cookies,
            cookies_v2,
            local_storage,
            session_storage,
            viewport,
            dialog_policy,
            dialog_prompt_text,
        }));
    }

    pub(super) async fn on_console(
        &mut self,
        filter: ConsoleFilter,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        let Self {
            page,
            console_ring,
            console_subs,
            ..
        } = self;
        drain_console_publish(page, console_ring, console_subs);
        let total = console_ring.len();
        let mut messages: Vec<Value> = console_ring
            .iter()
            .filter(|e| filter.matches(e))
            .cloned()
            .collect();
        let matched = messages.len();
        if let Some(cap) = filter.limit
            && messages.len() > cap
        {
            messages = messages.split_off(messages.len() - cap);
        }
        let payload = serde_json::json!({
            "url": page.url(),
            "total": total,
            "matched": matched,
            "messages": messages,
        });
        let _ = reply.send(Ok(payload.to_string()));
    }

    pub(super) async fn on_dialog(
        &mut self,
        action: String,
        prompt_text: Option<String>,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        let Self {
            page,
            console_ring,
            console_subs,
            ..
        } = self;
        let out = match action.as_str() {
            "list" => {
                drain_console_publish(page, console_ring, console_subs);
                let (accept, prompt_text) = page.inner.dialog_policy();
                let dialogs: Vec<Value> = console_ring
                    .iter()
                    .filter(|e| e["level"] == "dialog")
                    .cloned()
                    .collect();
                Ok(serde_json::json!({
                    "policy": if accept { "accept" } else { "dismiss" },
                    "prompt_text": prompt_text,
                    "dialogs": dialogs,
                })
                .to_string())
            }
            "accept" | "dismiss" => {
                page.inner
                    .set_dialog_policy(action == "accept", prompt_text);
                let (accept, prompt_text) = page.inner.dialog_policy();
                Ok(serde_json::json!({
                    "policy": if accept { "accept" } else { "dismiss" },
                    "prompt_text": prompt_text,
                })
                .to_string())
            }
            other => Err(format!(
                "unknown dialog action {:?} (expected list | accept | dismiss)",
                other
            )),
        };
        let _ = reply.send(out);
    }

    pub(super) async fn on_cookies(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        self.drain_pending_navigation().await;
        let Self { page, .. } = self;
        let url_str = page.url();
        // The jar owns the Set-Cookie export form. Domain stays as
        // stored, so a sibling-domain cookie survives snapshot/clone.
        let cookies = page.context.cookie_jar.export_set_cookie_lines();
        let resp = serde_json::json!({ "url": url_str, "cookies": cookies });
        let _ = reply.send(Ok(resp.to_string()));
    }

    pub(super) async fn on_cookie_meta(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        self.drain_pending_navigation().await;
        let Self { page, .. } = self;
        // #102: metadata-only view — which cookies exist
        // and how they're scoped (domain/path/flags/
        // expiry), never the values. Cookie values are
        // credentials; the account face already holds
        // that line (AccountSummary), this is the same
        // discipline one layer down.
        let url_str = page.url();
        let cookies = page.context.cookie_jar.get_all_cookie_metadata();
        let resp = serde_json::json!({ "url": url_str, "cookies": cookies });
        let _ = reply.send(Ok(resp.to_string()));
    }

    pub(super) async fn on_cookie_trace(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        self.drain_pending_navigation().await;
        let Self { page, .. } = self;
        // #203: the mutation ring — the metadata-only
        // answer to "which response deleted unb/sn",
        // "which redirect hop minted the SSO cookie".
        // Read-only, values never enter the rows.
        let url_str = page.url();
        let trace = page.context.cookie_jar.cookie_trace();
        let resp = serde_json::json!({
            "url": url_str,
            "total": trace.len(),
            "trace": trace,
        });
        let _ = reply.send(Ok(resp.to_string()));
    }

    pub(super) async fn on_export(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        let Self { recorder, .. } = self;
        let jsonl = recorder
            .iter()
            .filter_map(|a| serde_json::to_string(a).ok())
            .collect::<Vec<_>>()
            .join("\n");
        let _ = reply.send(Ok(jsonl));
    }
    pub(super) async fn on_har(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        let Self { page, .. } = self;
        let record = page.inner.navigation_record();
        let title = page
            .evaluate_with_timeout("document.title", std::time::Duration::from_secs(5))
            .as_str()
            .unwrap_or("")
            .to_string();
        let events = &record.events;
        let body_of = |rid: &str| page.inner.get_response_body(rid);
        let har = crate::har::har_log(&title, events, &body_of);
        let _ = reply.send(Ok(har.to_string()));
    }

    #[allow(clippy::too_many_arguments)] // one arg per screenshot protocol field
    pub(super) async fn on_screenshot(
        &mut self,
        width: Option<u32>,
        height: Option<u32>,
        full_page: bool,
        selector: Option<String>,
        selector_all: bool,
        dpr: Option<f32>,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        self.drain_pending_navigation().await;
        #[cfg(feature = "screenshot")]
        {
            let result = crate::session::screenshot::screenshot(
                &mut self.page,
                width,
                height,
                full_page,
                selector.as_deref(),
                selector_all,
                dpr,
            )
            .await;
            let _ = reply.send(result);
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (&width, &height, &full_page, &selector, &selector_all, &dpr);
            let _ = reply.send(Err(
                "session screenshot requires the `screenshot` feature".to_string()
            ));
        }
    }

    #[cfg(feature = "screenshot")]
    pub(super) async fn on_capture_rgba(
        &mut self,
        full_page: bool,
        scale: f32,
        clip: Option<(f32, f32, f32, f32)>,
        reply: super::super::super::commands::CaptureRgbaReply,
    ) {
        self.drain_pending_navigation().await;
        let out = self
            .page
            .inner
            .capture_rgba(diting::diting_browser::CaptureRgbaRequest {
                width: None,
                height: None,
                full_page,
                selector: None,
                selector_all: false,
                scale,
                clip,
            })
            .await
            .map(|frame| (frame.width, frame.height, frame.rgba));
        let _ = reply.send(out);
    }

    #[cfg(all(feature = "screenshot", feature = "authoring"))]
    async fn composite_print_iframes(
        &mut self,
        pages: &mut [crate::authoring::pages::PageImage],
        text_ops: &mut [Vec<diting::diting_layout::paint::PdfOp>],
        selected: &[usize],
    ) {
        const IFRAME_PRINT_PROBE_JS: &str = "(function(){\
            var c=globalThis.__diting_cdp;\
            if(!c||typeof c.iframeHandles!=='function'||!document.querySelector('iframe'))return [];\
            var out=[];\
            function parseColor(s){\
                var m=/rgba?\\(\\s*(\\d+)\\s*,\\s*(\\d+)\\s*,\\s*(\\d+)/i.exec(String(s||''));\
                return m?[+m[1],+m[2],+m[3],255]:[0,0,0,255];\
            }\
            function collectTexts(doc,win,ox,oy,outT){\
                if(!doc||!doc.body||outT.length>=256)return;\
                var stack=[doc.body];\
                var skip={SCRIPT:1,STYLE:1,NOSCRIPT:1,TEMPLATE:1,IFRAME:1};\
                while(stack.length&&outT.length<256){\
                    var node=stack.pop();\
                    if(!node)continue;\
                    if(node.nodeType===1){\
                        if(skip[node.tagName])continue;\
                        try{var cs=win.getComputedStyle(node);if(cs&&(cs.display==='none'||cs.visibility==='hidden'))continue;}catch(_){}\
                        var ch=node.childNodes;\
                        if(ch)for(var ci=ch.length-1;ci>=0;ci--)stack.push(ch[ci]);\
                    }else if(node.nodeType===3){\
                        var raw=String(node.nodeValue||'');\
                        if(!raw.trim())continue;\
                        var par=node.parentElement||doc.body;\
                        var x=ox,y=oy,w=300,fs=16,lh=20,bold=false,mono=false,col=[0,0,0,255];\
                        try{\
                            var pcs=win.getComputedStyle(par);\
                            if(pcs){\
                                fs=parseFloat(pcs.fontSize)||16;\
                                lh=parseFloat(pcs.lineHeight)||(fs*1.2);\
                                var fw=String(pcs.fontWeight||'');\
                                bold=fw==='bold'||fw==='bolder'||(+fw>=600);\
                                mono=/mono/i.test(String(pcs.fontFamily||''));\
                                col=parseColor(pcs.color);\
                            }\
                            var r=null;\
                            if(typeof doc.createRange==='function'){\
                                var rng=doc.createRange();rng.selectNodeContents(node);\
                                var rr=rng.getBoundingClientRect();\
                                if(rr&&rr.width>0&&rr.height>0)r=rr;\
                            }\
                            if(!r&&par&&typeof par.getBoundingClientRect==='function')r=par.getBoundingClientRect();\
                            if(r&&isFinite(r.left)&&isFinite(r.top)){\
                                x=ox+r.left;y=oy+r.top;\
                                if(r.width>0)w=r.width;\
                            }\
                        }catch(_){}\
                        outT.push([raw,x,y,w,fs,lh,bold,mono,col[0],col[1],col[2]]);\
                    }\
                }\
            }\
            function walk(doc,win,ox,oy,depth){\
                if(!doc||depth>4||out.length>=16)return;\
                var ls=doc.querySelectorAll?doc.querySelectorAll('iframe'):[];\
                for(var i=0;i<ls.length&&out.length<16;i++){\
                    var f=ls[i];\
                    try{var cs=win.getComputedStyle(f);if(cs&&(cs.display==='none'||cs.visibility==='hidden'))continue;}catch(_){}\
                    var h=c.iframeHandles(f,true),kd=(h&&h.doc)||null,kw=(h&&h.win)||null;\
                    if(!kd)continue;\
                    var re=(kd._root)||(kd.documentElement)||null;\
                    var nid=re&&globalThis._nodeId?globalThis._nodeId(re):0;\
                    var g=c.iframeHostGeom?c.iframeHostGeom(f,''):null,fx,fy,cw,ch;\
                    if(g&&g.length>=15&&g[2]>0&&g[3]>0){\
                        var lx=g[0]+g[12],ly=g[1]+g[13];\
                        fx=g[4]*lx+g[6]*ly+g[8]+g[10];fy=g[5]*lx+g[7]*ly+g[9]+g[11];\
                        cw=g[2];ch=g[3];\
                    }else{\
                        var r=f.getBoundingClientRect();\
                        if(!r||r.width<=0||r.height<=0)continue;\
                        fx=r.left;fy=r.top;cw=r.width;ch=r.height;\
                    }\
                    var ax=ox+fx,ay=oy+fy,texts=[];\
                    collectTexts(kd,kw||win,ax,ay,texts);\
                    out.push({nid:nid||0,x:ax,y:ay,w:cw,h:ch,texts:texts});\
                    walk(kd,kw||win,ax,ay,depth+1);\
                }\
            }\
            walk(document,window,0,0,0);\
            return out;\
        })()";

        let Ok(Value::Array(iframes)) = self
            .page
            .evaluate_async_checked_privileged(IFRAME_PRINT_PROBE_JS, Some(2_000))
            .await
        else {
            return;
        };
        if iframes.is_empty() {
            return;
        }
        let fonts = diting::diting_fonts::font_book();
        for item in iframes {
            let nid = item.get("nid").and_then(Value::as_u64).unwrap_or(0) as u32;
            let fx = item.get("x").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let fy = item.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let fw = item.get("w").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let fh = item.get("h").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            if !fx.is_finite() || !fy.is_finite() || fw <= 0.0 || fh <= 0.0 {
                continue;
            }
            let sub_frame = (nid > 0)
                .then(|| {
                    self.page.inner.subdoc_band_frame_dpr(
                        nid,
                        (fw.clamp(1.0, 4096.0), fh.clamp(1.0, 4096.0)),
                        1.0,
                    )
                })
                .flatten();
            let texts = item
                .get("texts")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for &page_num in selected {
                let idx = page_num - 1;
                let Some(p) = pages.get_mut(idx) else {
                    continue;
                };
                let band_top = p.origin_y;
                let band_bot = p.origin_y + p.height as f32;
                if fy + fh <= band_top || fy >= band_bot {
                    continue;
                }
                if let Some(ref sf) = sub_frame {
                    diting::diting_js::ops::blit_rgba_clipped(
                        &mut p.rgba,
                        p.width as usize,
                        p.height as usize,
                        &sf.rgba,
                        sf.width as usize,
                        sf.height as usize,
                        fx.round() as i64,
                        (fy - band_top).round() as i64,
                    );
                }
                let mut paint_items = Vec::new();
                for t in &texts {
                    let Some(arr) = t.as_array() else { continue };
                    let Some(s) = arr.first().and_then(Value::as_str) else {
                        continue;
                    };
                    let tx = arr.get(1).and_then(Value::as_f64).unwrap_or(fx as f64) as f32;
                    let ty = arr.get(2).and_then(Value::as_f64).unwrap_or(fy as f64) as f32;
                    let tw = arr.get(3).and_then(Value::as_f64).unwrap_or(fw as f64) as f32;
                    let fs = arr.get(4).and_then(Value::as_f64).unwrap_or(16.0) as f32;
                    let lh = arr
                        .get(5)
                        .and_then(Value::as_f64)
                        .unwrap_or((fs * 1.2) as f64) as f32;
                    let bold = arr.get(6).and_then(Value::as_bool).unwrap_or(false);
                    let mono = arr.get(7).and_then(Value::as_bool).unwrap_or(false);
                    let r = arr.get(8).and_then(Value::as_u64).unwrap_or(0).min(255) as u8;
                    let g = arr.get(9).and_then(Value::as_u64).unwrap_or(0).min(255) as u8;
                    let b = arr.get(10).and_then(Value::as_u64).unwrap_or(0).min(255) as u8;
                    if ty + lh < band_top || ty > band_bot {
                        continue;
                    }
                    paint_items.push(diting::diting_layout::PaintItem::Text {
                        text: s.to_string(),
                        font_size: fs.max(1.0),
                        bold,
                        color: [r, g, b, 255],
                        line_height: lh.max(fs),
                        x: tx,
                        y: ty - band_top,
                        wrap_at: tw.max(1.0),
                        gradient: None,
                        decorations: diting::diting_css::TextDecorations::default(),
                        mono,
                        word_spacing: 0.0,
                        truncate_at: None,
                        tokens: None,
                        ws: diting::diting_css::WhiteSpace::Normal,
                        text_shadow: None,
                        small_caps: false,
                        han: None,
                        last_line_align: None,
                        src: None,
                    });
                }
                if !paint_items.is_empty()
                    && let Some(ops_dst) = text_ops.get_mut(idx)
                {
                    let (iframe_ops, _) =
                        diting::diting_layout::paint::pdf_text_ops(&paint_items, &fonts);
                    if !iframe_ops.is_empty() {
                        ops_dst.push(diting::diting_layout::paint::PdfOp::Clip {
                            x: fx,
                            y: fy - band_top,
                            w: fw,
                            h: fh,
                        });
                        ops_dst.extend(iframe_ops);
                        ops_dst.push(diting::diting_layout::paint::PdfOp::PopClip);
                    }
                }
            }
        }
    }

    #[cfg(all(feature = "screenshot", feature = "authoring"))]
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn on_print_to_pdf(
        &mut self,
        paper_w_in: f64,
        paper_h_in: f64,
        margin_top: f64,
        margin_bottom: f64,
        margin_left: f64,
        margin_right: f64,
        scale: f64,
        page_ranges: String,
        reply: oneshot::Sender<
            Result<Result<Vec<u8>, super::super::super::commands::PrintToPdfError>, String>,
        >,
    ) {
        use super::super::super::commands::PrintToPdfError;
        use crate::authoring::pages::{
            MAX_PAGE_PIXELS, PageError, PageImage, PageMode, PagePumpOptions, PdfPageLayout,
            jpeg_of, pdf_of_pages_with_layout, render_page_set_with, rle_rgb_or_solid_of,
        };

        self.drain_pending_navigation().await;
        let printable_w = (((paper_w_in - margin_left - margin_right).max(1.0 / 72.0)) * 96.0
            / scale)
            .clamp(1.0, 8192.0) as f32;
        let printable_h = (((paper_h_in - margin_top - margin_bottom).max(1.0 / 72.0)) * 96.0
            / scale)
            .clamp(1.0, 8192.0) as f32;
        let page_px = (printable_w.ceil() as u64).saturating_mul(printable_h.ceil() as u64);
        if page_px == 0 || page_px > MAX_PAGE_PIXELS {
            let _ = reply.send(Ok(Err(PrintToPdfError::Refused(format!(
                "page dimensions {}x{} exceed the {MAX_PAGE_PIXELS}-pixel limit",
                printable_w.ceil() as u32,
                printable_h.ceil() as u32
            )))));
            return;
        }

        // Snapshot session emulation so print layout & `@media print` never leak
        // back onto the live interactive tab.
        let prev_vp = self.page.inner.viewport_override();
        let prev_dpr = self.page.inner.dpr_override();
        let prev_screen = self.page.inner.screen_override();
        let prev_media = self.page.inner.emulated_media();

        self.page
            .inner
            .set_viewport_override(printable_w, printable_h, false, Some(1.0));
        self.page
            .inner
            .set_emulated_media(None, Some(Some("print".to_string())));
        let _ = self.page.inner.load_demanded_css_background_images().await;
        self.page.inner.load_demanded_css_resources().await;
        self.page.inner.sync_canvas_bitmaps();

        let opts = PagePumpOptions {
            mode: PageMode::BrowserPrint,
            page_size: (printable_w, printable_h),
            max_pages: 500,
            collect_text: true,
        };
        let rendered = render_page_set_with(&mut self.page.inner, &opts, None).await;

        let (mut pages, mut text_ops) = match rendered {
            Ok(set) if !set.pages.is_empty() => (set.pages, set.text_ops),
            Ok(_) | Err(PageError::EmptyDocument) => {
                // Chrome prints an empty / `about:blank` document as one blank page.
                let w = printable_w.round().clamp(1.0, 8192.0) as u32;
                let h = printable_h.round().clamp(1.0, 8192.0) as u32;
                let rgba = vec![255u8; (w as usize) * (h as usize) * 4];
                (
                    vec![PageImage {
                        rgba,
                        width: w,
                        height: h,
                        origin_y: 0.0,
                    }],
                    vec![Vec::new()],
                )
            }
            Err(e) => {
                self.page
                    .inner
                    .restore_viewport_state(prev_vp, prev_dpr, prev_screen);
                self.page.inner.restore_emulated_media(prev_media);
                self.page.band_frame_cache = None;
                let _ = reply.send(Ok(Err(PrintToPdfError::Failed(e.to_string()))));
                return;
            }
        };

        let mut selected =
            match super::super::super::commands::parse_pdf_page_ranges(&page_ranges, pages.len()) {
                Ok(s) => s,
                Err(e) => {
                    self.page
                        .inner
                        .restore_viewport_state(prev_vp, prev_dpr, prev_screen);
                    self.page.inner.restore_emulated_media(prev_media);
                    self.page.band_frame_cache = None;
                    let _ = reply.send(Ok(Err(e)));
                    return;
                }
            };
        selected.sort_unstable();

        // Composite visible `<iframe>` raster + vector text while still in the
        // print viewport / `@media print` context, then restore live state.
        self.composite_print_iframes(&mut pages, &mut text_ops, &selected)
            .await;

        self.page
            .inner
            .restore_viewport_state(prev_vp, prev_dpr, prev_screen);
        self.page.inner.restore_emulated_media(prev_media);
        self.page.band_frame_cache = None;

        const MAX_PDF_BYTES: usize = 64 * 1024 * 1024;
        const MAX_LOSSLESS_RLE_PAGE_BYTES: usize = 512 * 1024;
        let mut encoded_pages: Vec<(u32, u32, Vec<u8>, usize)> = Vec::with_capacity(selected.len());
        let mut total_encoded = 0usize;
        for page_num in selected {
            let idx = page_num - 1;
            let p = &pages[idx];
            let enc = match rle_rgb_or_solid_of(p.width, p.height, &p.rgba) {
                Ok(rle) if rle.len() <= MAX_LOSSLESS_RLE_PAGE_BYTES => Ok(rle),
                _ => jpeg_of(p.width, p.height, &p.rgba, 90),
            };
            match enc {
                Ok(j) => {
                    total_encoded = total_encoded.saturating_add(j.len());
                    if total_encoded > MAX_PDF_BYTES {
                        let _ = reply.send(Ok(Err(PrintToPdfError::Failed(format!(
                            "encoded PDF output exceeded {MAX_PDF_BYTES} byte cap"
                        )))));
                        return;
                    }
                    encoded_pages.push((p.width, p.height, j, idx));
                }
                Err(e) => {
                    let _ = reply.send(Ok(Err(PrintToPdfError::Failed(e))));
                    return;
                }
            }
        }
        let empty_ops: [diting::diting_layout::paint::PdfOp; 0] = [];
        let pdf_refs: Vec<(u32, u32, &[u8], &[diting::diting_layout::paint::PdfOp])> =
            encoded_pages
                .iter()
                .map(|(w, h, j, idx)| {
                    let ops = text_ops.get(*idx).map(Vec::as_slice).unwrap_or(&empty_ops);
                    (*w, *h, j.as_slice(), ops)
                })
                .collect();
        let pdf_bytes = pdf_of_pages_with_layout(
            &pdf_refs,
            Some(PdfPageLayout {
                paper_width_pt: paper_w_in * 72.0,
                paper_height_pt: paper_h_in * 72.0,
                margin_left_pt: margin_left * 72.0,
                margin_top_pt: margin_top * 72.0,
                scale,
            }),
        );
        if pdf_bytes.len() > MAX_PDF_BYTES {
            let _ = reply.send(Ok(Err(PrintToPdfError::Failed(format!(
                "PDF output ({} B) exceeded {MAX_PDF_BYTES} B cap",
                pdf_bytes.len()
            )))));
            return;
        }
        let _ = reply.send(Ok(Ok(pdf_bytes)));
    }

    pub(super) async fn on_wait(
        &mut self,
        selector: Option<String>,
        predicate: Option<String>,
        timeout_ms: u64,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        let Self { page, .. } = self;
        let result = if selector.is_some() == predicate.is_some() {
            Err("wait takes exactly one of `selector` or `predicate`".to_string())
        } else {
            crate::session::interact::wait(
                page,
                selector.as_deref(),
                predicate.as_deref(),
                timeout_ms,
            )
            .await
        };
        let _ = reply.send(result);
    }

    pub(super) async fn on_challenges(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        // Generic, site-agnostic DOM probe across the main document and
        // live same-process iframes so visible human-verification widgets
        // (sliders / CAPTCHAs) surface promptly for `/live` takeover even
        // when no private `DITING_RISK_SIGNALS` table is configured.
        const DOM_CHALLENGE_PROBE: &str = r#"(function(){
          var out = [];
          var seen = {};
          function pushGate(kind, inIframe, rect, hint) {
            if (out.length >= 6) return;
            var key = kind + '|' + (inIframe ? 1 : 0) + '|' + String(hint).slice(0, 60);
            if (seen[key]) return;
            seen[key] = 1;
            out.push({ kind: kind, in_iframe: !!inIframe, rect: rect, hint: String(hint).trim().slice(0, 120) });
          }
          function visRect(el, offX, offY) {
            try {
              var cs = getComputedStyle(el);
              if (cs && (cs.display === 'none' || cs.visibility === 'hidden' || Number(cs.opacity) === 0)) return null;
              var r = el.getBoundingClientRect();
              if (!r || r.width < 12 || r.height < 12) return null;
              return [Math.round(r.left + offX), Math.round(r.top + offY), Math.round(r.width), Math.round(r.height)];
            } catch (e) { return null; }
          }
          var SLIDER_SEL = '[id*="nc_1"],[class*="nc-container"],[class*="nc_wrapper"],[id*="baxia"],[class*="baxia-dialog"],[class*="geetest"],[id*="geetest"],[class*="slideverify"],[id*="slideverify"],[class*="slider-verify"],[class*="滑块"],[id*="滑块"]';
          var CAPTCHA_SEL = '.g-recaptcha,.h-captcha,.cf-turnstile,iframe[src*="captcha"],iframe[src*="punish"],iframe[src*="turnstile"],iframe[src*="geetest"],iframe[src*="baxia"],iframe[src*="recaptcha"],iframe[src*="hcaptcha"]';
          var SLIDER_TXT = /(请按住滑块|拖动下方滑块|拖动滑块|滑动验证|向右滑动|滑动拼图|slide to verify)/i;
          var TITLE_TXT = /(验证码拦截|安全验证|人机验证|行为验证|Just a moment|Attention Required)/i;
          function scanDoc(doc, inIframe, offX, offY, depth) {
            if (!doc || depth > 2 || out.length >= 6) return;
            try {
              var title = String(doc.title || '');
              if (TITLE_TXT.test(title)) pushGate('captcha', inIframe, null, 'title:' + title);
            } catch (e) {}
            try {
              var els = doc.querySelectorAll(SLIDER_SEL);
              for (var i = 0; i < els.length && i < 6; i++) {
                var r = visRect(els[i], offX, offY);
                if (r) {
                  var h = (els[i].id || '') + ' ' + (els[i].getAttribute('class') || '');
                  pushGate('slider', inIframe, r, h || els[i].tagName);
                }
              }
            } catch (e) {}
            try {
              var cels = doc.querySelectorAll(CAPTCHA_SEL);
              for (var j = 0; j < cels.length && j < 6; j++) {
                var cr = visRect(cels[j], offX, offY);
                if (cr) {
                  var ch = (cels[j].getAttribute('src') || '') + ' ' + (cels[j].id || '') + ' ' + (cels[j].getAttribute('class') || '');
                  pushGate('captcha', inIframe, cr, ch || cels[j].tagName);
                }
              }
            } catch (e) {}
            try {
              var txt = (doc.body && doc.body.innerText) ? String(doc.body.innerText).slice(0, 1200) : '';
              var m = SLIDER_TXT.exec(txt);
              if (m) pushGate('slider', inIframe, null, 'text:' + m[0]);
            } catch (e) {}
            try {
              var frames = doc.querySelectorAll('iframe');
              for (var k = 0; k < frames.length && k < 16 && out.length < 6; k++) {
                var fr = frames[k];
                var idoc = null;
                try { idoc = fr.contentDocument; } catch (e) {}
                if (!idoc) continue;
                var fx = offX, fy = offY;
                try {
                  var br = fr.getBoundingClientRect();
                  if (br) { fx += br.left; fy += br.top; }
                } catch (e) {}
                scanDoc(idoc, true, fx, fy, depth + 1);
              }
            } catch (e) {}
          }
          scanDoc(document, false, 0, 0, 0);
          return JSON.stringify(out);
        })()"#;

        let Self {
            page,
            session_id,
            account,
            ..
        } = self;
        let record = page.inner.navigation_record();
        let events = &record.events;
        let body_of = |rid: &str| page.inner.get_response_body(rid);
        let rows = crate::har::challenge_rows(events, &body_of);
        let dom_gates: Vec<Value> = page
            .inner
            .evaluate_with_timeout_result(
                DOM_CHALLENGE_PROBE,
                std::time::Duration::from_millis(800),
            )
            .ok()
            .and_then(|v| v.as_str().and_then(|s| serde_json::from_str(s).ok()))
            .unwrap_or_default();
        let needs_human = !rows.is_empty() || !dom_gates.is_empty();
        let mut payload = serde_json::json!({
            "url": page.url(),
            "total": rows.len(),
            "events": rows,
            "dom_gates": dom_gates,
            "needs_human": needs_human,
        });
        if needs_human {
            if let Some((_, name)) = &account {
                payload["account"] = json!(name);
            }
            let live_url = format!("/live?session={session_id}");
            payload["live_url"] = json!(live_url);
            // Human handoff: detect and surface promptly, never auto-bypass.
            // A person opens `/live?session=<id>`, drags/solves the challenge
            // directly on the live session, and subsequent actions reuse the
            // verified session cookies.
            payload["handoff"] = json!(format!(
                "verification gate detected — hand this session to a human: open \
                 {live_url} in a browser (this engine's HTTP port; clicks, drags \
                 and typing land on the real page), complete the verification \
                 there, then continue in this session"
            ));
        } else {
            payload["note"] = json!(
                "no known challenge signatures or visible verification widgets in this \
                 session — absence of a wall, not a login verdict; check auth state \
                 separately (session_verdict / account_verify)"
            );
        }
        let _ = reply.send(Ok(payload.to_string()));
    }

    pub(super) async fn on_verdict(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        let Self {
            page,
            console_ring,
            console_subs,
            session_id,
            account,
            ..
        } = self;
        // The fact sheet's inputs, all eval-free: the
        // risk-control rows, the main document's
        // status/size, console errors, and the current
        // URL. The classification itself is pure code
        // (verdict.rs) — no model, no page scripts.
        let started = std::time::Instant::now();
        drain_console_publish(page, console_ring, console_subs);
        let record = page.inner.navigation_record();
        let events = &record.events;
        let body_of = |rid: &str| page.inner.get_response_body(rid);
        let rows = crate::har::challenge_rows(events, &body_of);
        let doc = events
            .iter()
            .rev()
            .find(|e| e.resource_type == "Document" && e.status != 0);
        let console_errors: Vec<&Value> = console_ring
            .iter()
            .filter(|e| e["level"] == "error")
            .collect();
        let console_last: Vec<String> = console_errors
            .iter()
            .rev()
            .take(3)
            .rev()
            .filter_map(|e| {
                e["text"]
                    .as_str()
                    .map(|s| s.chars().take(160).collect::<String>())
            })
            .collect();
        let input = crate::verdict::VerdictInput {
            url: &page.url(),
            session_id,
            account: account.as_ref().map(|(_, name)| name.as_str()),
            challenge_events: rows.len(),
            doc_status: doc.map(|e| e.status),
            doc_bytes: doc.map(|e| e.body_size),
            requests: events.len(),
            console_errors: console_errors.len(),
            console_last,
        };
        let payload = crate::verdict::fact_sheet(&input, started.elapsed().as_millis() as u64);
        let _ = reply.send(Ok(payload.to_string()));
    }
}
