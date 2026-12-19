//! Native V8 page helpers replacing the remaining embedded JS snippets in
//! `diting_page` (Phase F1):
//! - `export_rendered_text` (replaces `RENDERED_BODY_AND_FRAMES_TEXT_JS` +
//!   selector `innerText` snippet in `readiness.rs`)
//! - `report_cached_module_error` / `report_syntax_error` (replaces
//!   `scripts/helpers.rs` module error reporting snippets)
//! - `timezone_id_supported` (replaces `viewport.rs` `Intl.DateTimeFormat` check)

use std::collections::VecDeque;
use v8::Local;

use super::subresource_boot::{
    call_method, el_get_attr, el_has_attr, get_fn, get_obj, get_prop, get_str_opt, s_val, set_prop,
};
use super::JsRuntime;

fn trim_probe(s: &str) -> String {
    s.trim().chars().take(80).collect()
}

fn collapsed_len(s: &str) -> usize {
    let mut len = 0usize;
    let mut in_ws = false;
    for ch in s.trim().chars() {
        if ch.is_whitespace() {
            if !in_ws {
                len += 1;
                in_ws = true;
            }
        } else {
            len += 1;
            in_ws = false;
        }
    }
    len
}

fn veil_text_walk(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    gcs: Option<Local<'_, v8::Function>>,
    node: Local<'_, v8::Object>,
    out: &mut String,
    depth: usize,
) {
    if depth > 256 {
        return;
    }
    let nt = get_prop(scope, node, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 3 {
        if let Some(d) = get_str_opt(scope, node, "data") {
            out.push_str(&d);
        }
        return;
    }
    if nt != 1 {
        return;
    }
    let tag = get_str_opt(scope, node, "tagName")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(
        tag.as_str(),
        "script" | "style" | "noscript" | "template" | "svg"
    ) {
        return;
    }
    if el_has_attr(scope, node, "hidden") {
        let hv = el_get_attr(scope, node, "hidden")
            .unwrap_or_default()
            .to_ascii_lowercase();
        if hv != "until-found" {
            return;
        }
    }
    if tag == "dialog" && !el_has_attr(scope, node, "open") {
        return;
    }
    if el_has_attr(scope, node, "popover") {
        return;
    }
    if el_get_attr(scope, node, "aria-hidden").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        return;
    }
    let cs = gcs.and_then(|f| {
        v8::tc_scope!(let tc, scope);
        let r = f
            .call(tc, global.into(), &[node.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            tc.reset();
            return None;
        }
        r
    });
    let display = cs.and_then(|o| get_str_opt(scope, o, "display"));
    if display.as_deref() == Some("none") {
        return;
    }
    let blk = display.as_deref() != Some("inline");
    if blk {
        out.push('\n');
    }
    let mut cur = get_obj(scope, node, "firstChild");
    while let Some(c) = cur {
        veil_text_walk(scope, global, gcs, c, out, depth + 1);
        cur = get_obj(scope, c, "nextSibling");
    }
    if blk {
        out.push('\n');
    }
}

fn collect_frames<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    let mut rq = VecDeque::new();
    rq.push_back(Local::new(scope, root));
    let seen = v8::Set::new(scope);
    let sel_frames = s_val(scope, "iframe, frame");
    let sel_star = s_val(scope, "*");
    while let Some(r) = rq.pop_front() {
        if seen.size() >= 64 {
            break;
        }
        if seen.has(scope, r.into()).unwrap_or(false) {
            continue;
        }
        let _ = seen.add(scope, r.into());
        v8::tc_scope!(let tc, scope);
        if let Some(fs) = call_method(tc, r, "querySelectorAll", &[sel_frames.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let flen = get_prop(tc, fs, "length")
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0);
            for i in 0..flen {
                if let Some(f) = fs
                    .get_index(tc, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    out.push(Local::new(tc, f));
                }
            }
        }
        if let Some(all) = call_method(tc, r, "querySelectorAll", &[sel_star.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let alen = get_prop(tc, all, "length")
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0)
                .min(3000);
            for j in 0..alen {
                if let Some(el) = all
                    .get_index(tc, j)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(sr) =
                        get_obj(tc, el, "_shadowRoot").or_else(|| get_obj(tc, el, "shadowRoot"))
                    {
                        if !seen.has(tc, sr.into()).unwrap_or(false) {
                            rq.push_back(Local::new(tc, sr));
                        }
                    }
                }
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    out
}

fn add_frames_text(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    depth: usize,
    out: &mut String,
) {
    if depth > 3 {
        return;
    }
    let frames = collect_frames(scope, doc);
    for frame in frames.into_iter().take(16) {
        let child = {
            v8::tc_scope!(let tc, scope);
            let c = get_obj(tc, frame, "_iframeDoc");
            if tc.has_caught() {
                tc.reset();
                None
            } else {
                c
            }
        };
        let Some(child) = child else {
            continue;
        };
        if let Some(body) = get_obj(scope, child, "body") {
            let a = get_str_opt(scope, body, "innerText").unwrap_or_default();
            let probe = trim_probe(&a);
            if !probe.is_empty() && !out.contains(&probe) {
                out.push('\n');
                out.push_str(&a);
            }
        }
        add_frames_text(scope, child, depth + 1, out);
    }
}

impl JsRuntime {
    /// Export raw rendered text from the live DOM (including Shadow DOM,
    /// `<slot>` projection, loaded `<iframe>` subdocuments, and visibility-veiled
    /// landmark fallbacks) natively via V8 APIs with zero JS script compilation.
    pub fn export_rendered_text_raw(&mut self, selector: Option<&str>) -> String {
        self.recover_heap_limit();
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return String::new();
            };

            if let Some(sel) = selector {
                let sv = s_val(tc, sel);
                let res = call_method(tc, doc, "querySelector", &[sv.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|el| get_str_opt(tc, el, "innerText"))
                    .unwrap_or_default();
                if tc.has_caught() {
                    tc.reset();
                    return String::new();
                }
                return res;
            }

            let mut b = get_obj(tc, doc, "body")
                .and_then(|body| get_str_opt(tc, body, "innerText"))
                .unwrap_or_default();
            if tc.has_caught() {
                tc.reset();
            }

            add_frames_text(tc, doc, 0, &mut b);

            let gcs = get_fn(tc, global, "getComputedStyle");

            let lm_sel = s_val(tc, "main, article");
            if let Some(landmarks) = call_method(tc, doc, "querySelectorAll", &[lm_sel.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let lm = get_prop(tc, landmarks, "length")
                    .and_then(|v| v.uint32_value(tc))
                    .unwrap_or(0)
                    .min(4);
                for j in 0..lm {
                    let Some(el) = landmarks
                        .get_index(tc, j)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        continue;
                    };
                    let mut lt = get_str_opt(tc, el, "innerText").unwrap_or_default();
                    if lt.trim().is_empty() {
                        if let Some(f) = gcs {
                            if let Some(lcs) = f
                                .call(tc, global.into(), &[el.into()])
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                let disp = get_str_opt(tc, lcs, "display").unwrap_or_default();
                                let vis = get_str_opt(tc, lcs, "visibility").unwrap_or_default();
                                if disp != "none" && vis == "hidden" {
                                    let mut buf = String::new();
                                    veil_text_walk(tc, global, gcs, el, &mut buf, 0);
                                    lt = buf;
                                }
                            }
                            if tc.has_caught() {
                                tc.reset();
                            }
                        }
                    }
                    let lprobe = trim_probe(&lt);
                    if !lprobe.is_empty() && !b.contains(&lprobe) {
                        b.push('\n');
                        b.push_str(&lt);
                    }
                }
            }

            if collapsed_len(&b) < 200 {
                if let (Some(body), Some(f)) = (get_obj(tc, doc, "body"), gcs) {
                    let blk_sel = s_val(tc, "div, section, main, article");
                    let skip_sel = s_val(
                        tc,
                        r#"nav, header, footer, aside, [role="navigation"], [role="menu"], [role="tooltip"]"#,
                    );
                    if let Some(blocks) =
                        call_method(tc, body, "querySelectorAll", &[blk_sel.into()])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let bm = get_prop(tc, blocks, "length")
                            .and_then(|v| v.uint32_value(tc))
                            .unwrap_or(0)
                            .min(16);
                        for k in 0..bm {
                            let Some(el) = blocks
                                .get_index(tc, k)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            else {
                                continue;
                            };
                            if call_method(tc, el, "closest", &[skip_sel.into()])
                                .is_some_and(|v| v.boolean_value(tc))
                            {
                                continue;
                            }
                            if tc.has_caught() {
                                tc.reset();
                                continue;
                            }
                            let Some(bcs) = f
                                .call(tc, global.into(), &[el.into()])
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            else {
                                if tc.has_caught() {
                                    tc.reset();
                                }
                                continue;
                            };
                            let disp = get_str_opt(tc, bcs, "display").unwrap_or_default();
                            let vis = get_str_opt(tc, bcs, "visibility").unwrap_or_default();
                            if disp == "none" || vis != "hidden" {
                                continue;
                            }
                            let mut vt = String::new();
                            veil_text_walk(tc, global, gcs, el, &mut vt, 0);
                            let vprobe = trim_probe(&vt);
                            if !vprobe.is_empty() && !b.contains(&vprobe) {
                                b.push('\n');
                                b.push_str(&vt);
                            }
                        }
                    }
                }
            }

            let title = get_str_opt(tc, doc, "title")
                .unwrap_or_default()
                .trim()
                .to_string();
            if !title.is_empty() && !b.contains(&title) {
                b = format!("{title}\n{b}");
            }
            if tc.has_caught() {
                tc.reset();
            }
            b
        })
    }

    /// Report a cached ES module error stored in `globalThis.__diting_modErrs[err_id]`
    /// to `globalThis.__diting_reportUncaughtError` natively via V8 APIs.
    pub fn report_cached_module_error(&mut self, err_id: usize, filename: &str) {
        self.recover_heap_limit();
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(errs) = get_obj(tc, global, "__diting_modErrs") else {
                return;
            };
            let Some(e) = errs
                .get_index(tc, err_id as u32)
                .filter(|v| !v.is_undefined())
            else {
                return;
            };
            if let Some(report) = get_fn(tc, global, "__diting_reportUncaughtError") {
                let fv = s_val(tc, filename);
                let _ = report.call(tc, global.into(), &[e, fv.into()]);
            }
            if tc.has_caught() {
                tc.reset();
            }
        });
    }

    /// Construct a V8 `SyntaxError(message)` and forward it to
    /// `globalThis.__diting_reportUncaughtError` natively via V8 APIs.
    pub fn report_syntax_error(&mut self, message: &str, filename: &str) {
        self.recover_heap_limit();
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            if let Some(report) = get_fn(tc, global, "__diting_reportUncaughtError") {
                let mv = s_val(tc, message);
                let err = v8::Exception::syntax_error(tc, mv);
                let fv = s_val(tc, filename);
                let _ = report.call(tc, global.into(), &[err, fv.into()]);
            }
            if tc.has_caught() {
                tc.reset();
            }
        });
    }

    /// Probe whether V8's ICU recognizes `tz` as a valid `Intl.DateTimeFormat`
    /// `timeZone` option natively with zero JS script compilation.
    pub fn timezone_id_supported(&mut self, tz: &str) -> bool {
        self.recover_heap_limit();
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(intl) = get_obj(tc, global, "Intl") else {
                return false;
            };
            let Some(dtf) = get_fn(tc, intl, "DateTimeFormat") else {
                return false;
            };
            let locale = s_val(tc, "en-US");
            let opts = v8::Object::new(tc);
            let tzv = s_val(tc, tz);
            set_prop(tc, opts, "timeZone", tzv.into());
            let ok = dtf
                .call(tc, intl.into(), &[locale.into(), opts.into()])
                .is_some()
                && !tc.has_caught();
            if tc.has_caught() {
                tc.reset();
            }
            ok
        })
    }
}
