//! Native V8 visible `<iframe>` geometry collector for screenshot, CDP, and
//! `/live` compositing.
//!
//! Reads the engine-private `diting#iframeDoc` slot (`diting_webidl::get_iframe_doc`)
//! instead of JS `iframe.contentDocument`, so cross-origin `<iframe>` subdocuments
//! (such as CAPTCHA/punish frames) are collected alongside same-origin iframes
//! without being blocked by Same-Origin Policy.

use v8::Local;

use super::JsRuntime;
use super::subresource_boot::{call_method, get_fn, get_obj, get_prop, get_str_opt, s_val};

/// Maximum number of visible iframes collected per frame capture.
const MAX_VISIBLE_IFRAMES: usize = 32;
/// Maximum nested iframe recursion depth.
const MAX_IFRAME_DEPTH: usize = 4;

/// Visible `<iframe>` placement in the top-level document (when `whole_document`
/// is true) or viewport (when `whole_document` is false), in CSS pixels.
#[derive(Clone, Debug)]
pub struct VisibleIframe {
    pub x: f64,
    pub y: f64,
    pub cw: f64,
    pub ch: f64,
    pub scale_x: f64,
    pub root_nid: u32,
    pub doc_url: String,
}

impl JsRuntime {
    /// Collect all visible `<iframe>` subdocuments (both same-origin and
    /// cross-origin, recursively up to [`MAX_IFRAME_DEPTH`]) with their
    /// CSS-pixel placement and orphan `DomTree` root `NodeId`.
    pub fn collect_visible_iframes(&mut self, whole_document: bool) -> Vec<VisibleIframe> {
        let mut out = Vec::new();
        self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return;
            };
            collect_in_doc(
                tc,
                global,
                global,
                doc,
                whole_document,
                0.0,
                0.0,
                1.0,
                0,
                &mut out,
            );
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
        out
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_in_doc(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    parent_win: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    whole_document: bool,
    parent_ox: f64,
    parent_oy: f64,
    parent_scale: f64,
    depth: usize,
    out: &mut Vec<VisibleIframe>,
) {
    if depth >= MAX_IFRAME_DEPTH || out.len() >= MAX_VISIBLE_IFRAMES {
        return;
    }

    let mut iframes: Vec<Local<'_, v8::Object>> = Vec::new();
    collect_iframe_elements_in_root(scope, doc, 0, &mut iframes);
    if iframes.is_empty() {
        return;
    }

    let (sx, sy) = if depth == 0 {
        (
            get_prop(scope, top_global, "scrollX")
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite())
                .unwrap_or(0.0),
            get_prop(scope, top_global, "scrollY")
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite())
                .unwrap_or(0.0),
        )
    } else if let Some(de) = get_obj(scope, doc, "documentElement") {
        (
            get_prop(scope, de, "scrollLeft")
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite())
                .unwrap_or(0.0),
            get_prop(scope, de, "scrollTop")
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite())
                .unwrap_or(0.0),
        )
    } else {
        (0.0, 0.0)
    };

    let geom_fn = diting_webidl::global_priv_get(scope, top_global, b"diting#g:iframeHostGeom")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let ivp_fn = if depth > 0 {
        get_fn(scope, top_global, "_ditingIframeViewport")
    } else {
        None
    };
    let gcs_fn = get_fn(scope, parent_win, "getComputedStyle")
        .or_else(|| get_fn(scope, top_global, "getComputedStyle"));

    for f in iframes {
        if out.len() >= MAX_VISIBLE_IFRAMES {
            break;
        }

        // Privileged SOP-bypassing handle first so cross-origin iframes are
        // never skipped when `f.contentDocument` returns `null`.
        let idoc = diting_webidl::get_iframe_doc(scope, f).or_else(|| {
            v8::tc_scope!(let tc, scope);
            let d = get_obj(tc, f, "contentDocument");
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                None
            } else {
                d
            }
        });
        let Some(idoc) = idoc else {
            continue;
        };

        let r_el = get_obj(scope, idoc, "_root").or_else(|| {
            v8::tc_scope!(let tc, scope);
            let de = get_obj(tc, idoc, "documentElement");
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                None
            } else {
                de
            }
        });
        let Some(r_el) = r_el else {
            continue;
        };
        let Some(root_nid) = diting_webidl::dom_wrapper::dom_node_nid(scope, r_el)
            .and_then(|n| u32::try_from(n).ok())
        else {
            continue;
        };

        // Skip explicitly hidden iframes (`display: none`, `visibility: hidden`,
        // `opacity: 0`) so hidden trackers never paint over visible content.
        if is_iframe_hidden(scope, parent_win, gcs_fn, f) {
            continue;
        }

        let parent_arg = if depth > 0 {
            ivp_fn
                .and_then(|fn_ivp| {
                    v8::tc_scope!(let tc, scope);
                    let res = fn_ivp
                        .call(tc, top_global.into(), &[f.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|ivp| get_str_opt(tc, ivp, "arg"));
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                        None
                    } else {
                        res
                    }
                })
                .unwrap_or_default()
        } else {
            String::new()
        };

        let geom = resolve_iframe_geom(
            scope,
            top_global,
            geom_fn,
            f,
            &parent_arg,
            whole_document && depth == 0,
            sx,
            sy,
        );
        let Some((local_x, local_y, cw, ch, scx)) = geom else {
            continue;
        };
        if cw <= 0.0 || ch <= 0.0 {
            continue;
        }

        let abs_x = parent_ox + local_x * parent_scale;
        let abs_y = parent_oy + local_y * parent_scale;
        let abs_scale = (parent_scale * scx).clamp(0.1, 4.0);
        let doc_url = {
            v8::tc_scope!(let tc, scope);
            let u = get_str_opt(tc, idoc, "URL").unwrap_or_default();
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                String::new()
            } else {
                u
            }
        };

        out.push(VisibleIframe {
            x: abs_x,
            y: abs_y,
            cw,
            ch,
            scale_x: abs_scale,
            root_nid,
            doc_url,
        });

        let child_win = diting_webidl::get_iframe_win(scope, f).unwrap_or(parent_win);
        collect_in_doc(
            scope,
            top_global,
            child_win,
            idoc,
            false,
            abs_x,
            abs_y,
            abs_scale,
            depth + 1,
            out,
        );
    }
}

const MAX_SHADOW_DEPTH: usize = 8;

/// Collect `<iframe>` elements within `root` (a `Document` or `ShadowRoot`)
/// plus any open `ShadowRoot`s attached to elements under `root`, capped at
/// [`MAX_VISIBLE_IFRAMES`].
fn collect_iframe_elements_in_root<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root: Local<'_, v8::Object>,
    shadow_depth: usize,
    out: &mut Vec<Local<'s, v8::Object>>,
) {
    if shadow_depth > MAX_SHADOW_DEPTH || out.len() >= MAX_VISIBLE_IFRAMES {
        return;
    }
    let sel = s_val(scope, "iframe");
    let list = {
        v8::tc_scope!(let tc, scope);
        let res = call_method(tc, root, "querySelectorAll", &[sel.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            None
        } else {
            res
        }
    };
    if let Some(list) = list {
        let len = get_prop(scope, list, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if out.len() >= MAX_VISIBLE_IFRAMES {
                break;
            }
            if let Some(f) = list
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                out.push(f);
            }
        }
    }
    if shadow_depth >= MAX_SHADOW_DEPTH || out.len() >= MAX_VISIBLE_IFRAMES {
        return;
    }
    // Also probe elements under `root` for open shadow roots so iframes
    // mounted inside Web Components are composited in screenshots too.
    let star = s_val(scope, "*");
    let all = {
        v8::tc_scope!(let tc, scope);
        let res = call_method(tc, root, "querySelectorAll", &[star.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            None
        } else {
            res
        }
    };
    let Some(all) = all else {
        return;
    };
    let all_len = get_prop(scope, all, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(4096);
    for i in 0..all_len {
        if out.len() >= MAX_VISIBLE_IFRAMES {
            break;
        }
        let Some(el) = all
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let sr = {
            v8::tc_scope!(let tc, scope);
            let r = get_obj(tc, el, "shadowRoot");
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                None
            } else {
                r
            }
        };
        if let Some(sr) = sr {
            collect_iframe_elements_in_root(scope, sr, shadow_depth + 1, out);
        }
    }
}

fn is_iframe_hidden(
    scope: &mut v8::PinScope<'_, '_>,
    parent_win: Local<'_, v8::Object>,
    gcs_fn: Option<Local<'_, v8::Function>>,
    f: Local<'_, v8::Object>,
) -> bool {
    let Some(gcs) = gcs_fn else {
        return false;
    };
    v8::tc_scope!(let tc, scope);
    let cs = gcs
        .call(tc, parent_win.into(), &[f.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return false;
    }
    let Some(cs) = cs else {
        return false;
    };
    if let Some(disp) = get_str_opt(tc, cs, "display")
        && disp.eq_ignore_ascii_case("none")
    {
        return true;
    }
    if let Some(vis) = get_str_opt(tc, cs, "visibility")
        && (vis.eq_ignore_ascii_case("hidden") || vis.eq_ignore_ascii_case("collapse"))
    {
        return true;
    }
    if let Some(op) = get_str_opt(tc, cs, "opacity")
        && let Ok(val) = op.trim().parse::<f64>()
        && val <= 0.0
    {
        return true;
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn resolve_iframe_geom(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    geom_fn: Option<Local<'_, v8::Function>>,
    f: Local<'_, v8::Object>,
    parent_arg: &str,
    whole: bool,
    sx: f64,
    sy: f64,
) -> Option<(f64, f64, f64, f64, f64)> {
    if let Some(ihg) = geom_fn {
        v8::tc_scope!(let tc, scope);
        let arg_v = s_val(tc, parent_arg);
        let g = ihg
            .call(tc, top_global.into(), &[f.into(), arg_v.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        } else if let Some(g) = g {
            let len = get_prop(tc, g, "length")
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0);
            if len >= 15 {
                let gn = |s: &mut v8::PinScope<'_, '_>, idx: u32| -> f64 {
                    g.get_index(s, idx)
                        .and_then(|v| v.number_value(s))
                        .filter(|v| v.is_finite())
                        .unwrap_or(0.0)
                };
                let (bx, by, cw_raw, ch_raw) = (gn(tc, 0), gn(tc, 1), gn(tc, 2), gn(tc, 3));
                if cw_raw > 0.0 && ch_raw > 0.0 {
                    let (a, b, c, d, ex, ey) = (
                        gn(tc, 4),
                        gn(tc, 5),
                        gn(tc, 6),
                        gn(tc, 7),
                        gn(tc, 8),
                        gn(tc, 9),
                    );
                    let (shx, shy, blpl, btpt, fixed) = (
                        gn(tc, 10),
                        gn(tc, 11),
                        gn(tc, 12),
                        gn(tc, 13),
                        gn(tc, 14) != 0.0,
                    );
                    let lx = bx + blpl;
                    let ly = by + btpt;
                    let x = a * lx + c * ly + ex + shx - if whole || fixed { 0.0 } else { sx };
                    let y = b * lx + d * ly + ey + shy - if whole || fixed { 0.0 } else { sy };
                    let scx = a.hypot(b);
                    let scx = if scx.is_finite() && scx > 0.0 {
                        scx
                    } else {
                        1.0
                    };
                    return Some((x, y, cw_raw.round(), ch_raw.round(), scx));
                }
            }
        }
    }

    v8::tc_scope!(let tc, scope);
    let r = call_method(tc, f, "getBoundingClientRect", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    let r = r?;
    let left = get_prop(tc, r, "left")
        .and_then(|v| v.number_value(tc))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let top = get_prop(tc, r, "top")
        .and_then(|v| v.number_value(tc))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let w = get_prop(tc, r, "width")
        .and_then(|v| v.number_value(tc))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let h = get_prop(tc, r, "height")
        .and_then(|v| v.number_value(tc))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let x = left + if whole { sx } else { 0.0 };
    let y = top + if whole { sy } else { 0.0 };
    Some((x, y, w.round(), h.round(), 1.0))
}
