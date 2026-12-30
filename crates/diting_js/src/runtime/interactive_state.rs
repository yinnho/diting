//! Native V8 interactive DOM state extractor (Phase F2).
//!
//! Replaces `diting-browser/src/session/interact.rs::STATE_SCRIPT` (344L) with
//! direct V8 C++ API calls and native `dom_wrapper::dom_node_nid` lookups —
//! zero JS compilation, zero `JSON.stringify` round-trip.

use std::collections::HashSet;
use std::time::Duration;

use serde_json::{Map, Value};
use v8::Local;

use super::JsRuntime;
use super::subresource_boot::{
    call_method, el_get_attr, el_has_attr, get_bool, get_fn, get_obj, get_prop, get_str_opt, s_val,
};

const INTERACTIVE_SELECTOR: &str = r#"a, button, input, select, textarea, [role="button"], [role="link"], [role="checkbox"], [role="radio"], [role="switch"], [role="tab"], [role="menuitem"], [role="combobox"], [role="textbox"], [onclick], [tabindex]"#;
const MAX_STATE_ELEMENTS: usize = 2000;
const MAX_NEST_DEPTH: usize = 16;

fn parse_js_px(s: &str) -> f64 {
    let trimmed = s.trim();
    let end = trimmed
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-')))
        .unwrap_or(trimmed.len());
    trimmed[..end].parse::<f64>().unwrap_or(0.0)
}

fn node_desc(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    let tag = get_str_opt(scope, el, "tagName")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if let Some(id) = get_str_opt(scope, el, "id").filter(|s| !s.is_empty()) {
        return format!("{tag}#{id}");
    }
    if let Some(nm) = el_get_attr(scope, el, "name").filter(|s| !s.is_empty()) {
        let short: String = nm.chars().take(32).collect();
        return format!("{tag}[name=\"{short}\"]");
    }
    tag
}

fn get_style<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    doc: Local<'s, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    v8::tc_scope!(let tc, scope);
    let owner_doc = get_obj(tc, el, "ownerDocument").unwrap_or_else(|| Local::new(tc, doc));
    let owner_win = get_obj(tc, owner_doc, "defaultView").or_else(|| {
        diting_webidl::get_iframe_el(tc, owner_doc)
            .and_then(|ifr| diting_webidl::get_iframe_win(tc, ifr))
    });
    let (gcs, recv) = if let Some(ow) = owner_win
        && let Some(f) = get_fn(tc, ow, "getComputedStyle")
    {
        (f, ow)
    } else {
        (
            get_fn(tc, global, "getComputedStyle")?,
            Local::new(tc, global),
        )
    };
    let res = gcs
        .call(tc, recv.into(), &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    res
}

fn is_same_origin_frame(
    scope: &mut v8::PinScope<'_, '_>,
    top_href: &str,
    top_origin: &str,
    iframe_el: Local<'_, v8::Object>,
    idoc: Local<'_, v8::Object>,
) -> bool {
    if el_has_attr(scope, iframe_el, "srcdoc") {
        return true;
    }
    let raw_src = el_get_attr(scope, iframe_el, "src")
        .unwrap_or_default()
        .trim()
        .to_string();
    if raw_src.is_empty() || raw_src == "about:blank" || raw_src == "about:srcdoc" {
        return true;
    }
    let mut child_href = get_str_opt(scope, idoc, "_url")
        .filter(|s| !s.is_empty())
        .or_else(|| get_str_opt(scope, idoc, "URL"))
        .unwrap_or_default();
    let top_url = url::Url::parse(top_href).ok();
    if child_href.is_empty() || child_href == "about:blank" || child_href == "about:srcdoc" {
        let Some(resolved) = top_url
            .as_ref()
            .and_then(|b| b.join(&raw_src).ok())
            .or_else(|| url::Url::parse(&raw_src).ok())
        else {
            return false;
        };
        child_href = resolved.into();
    }
    let Ok(child_url) = top_url
        .as_ref()
        .and_then(|b| b.join(&child_href).ok())
        .ok_or(())
        .or_else(|_| url::Url::parse(&child_href).map_err(|_| ()))
    else {
        return false;
    };
    let child_origin = child_url.origin().ascii_serialization();
    if child_origin == top_origin && top_origin != "null" {
        return true;
    }
    if top_origin == "null" && (child_href == "about:blank" || child_href == "about:srcdoc") {
        return true;
    }
    false
}

fn subtree_suppressed(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    cs: Option<Local<'_, v8::Object>>,
) -> bool {
    let tag = get_str_opt(scope, el, "tagName")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(
        tag.as_str(),
        "script" | "style" | "template" | "noscript" | "head"
    ) {
        return true;
    }
    if el_has_attr(scope, el, "inert") {
        return true;
    }
    if el_has_attr(scope, el, "hidden") {
        let hv = el_get_attr(scope, el, "hidden")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if hv != "until-found" {
            return true;
        }
    }
    if tag == "dialog" && !el_has_attr(scope, el, "open") {
        return true;
    }
    if el_get_attr(scope, el, "aria-hidden").is_some_and(|s| s.trim().eq_ignore_ascii_case("true"))
    {
        return true;
    }
    if cs.and_then(|c| get_str_opt(scope, c, "display")).as_deref() == Some("none") {
        return true;
    }
    false
}

fn node_nid(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> Option<u64> {
    diting_webidl::dom_wrapper::dom_node_nid(scope, el)
        .filter(|&n| n >= 0)
        .map(|n| n as u64)
}

fn is_interactive_el(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    sel_v: Local<'_, v8::String>,
    click_nids: &HashSet<u64>,
) -> bool {
    let tag = get_str_opt(scope, el, "tagName")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if tag == "input"
        && el_get_attr(scope, el, "type")
            .unwrap_or_default()
            .eq_ignore_ascii_case("hidden")
    {
        return false;
    }
    {
        v8::tc_scope!(let tc, scope);
        let matched =
            call_method(tc, el, "matches", &[sel_v.into()]).is_some_and(|v| v.boolean_value(tc));
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        } else if matched {
            return true;
        }
    }
    if let Some(nid) = node_nid(scope, el)
        && click_nids.contains(&nid)
    {
        return true;
    }
    !matches!(tag.as_str(), "html" | "body")
        && diting_webidl::has_event_listener(scope, el, "click")
}

fn is_visibly_interactive(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    cs: Option<Local<'_, v8::Object>>,
    box_w: f64,
    box_h: f64,
) -> bool {
    if let Some(cs) = cs {
        let vis = get_str_opt(scope, cs, "visibility").unwrap_or_default();
        if vis == "hidden" || vis == "collapse" {
            return false;
        }
        let op = get_str_opt(scope, cs, "opacity")
            .and_then(|s| s.trim().parse::<f64>().ok())
            .unwrap_or(1.0);
        let pe = get_str_opt(scope, cs, "pointerEvents").unwrap_or_default();
        if op == 0.0 && pe == "none" {
            return false;
        }
    }
    let ow = get_prop(scope, el, "offsetWidth")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let oh = get_prop(scope, el, "offsetHeight")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if ow == 0.0 && oh == 0.0 && box_w <= 0.0 && box_h <= 0.0 {
        return false;
    }
    if let Some(cs) = cs
        && box_w <= 1.0
        && box_h <= 1.0
    {
        let overflow = get_str_opt(scope, cs, "overflow").unwrap_or_default();
        let clip_path = get_str_opt(scope, cs, "clipPath").unwrap_or_default();
        let clip = get_str_opt(scope, cs, "clip").unwrap_or_default();
        let clipped = overflow == "hidden" || clip_path.contains("inset(50%") || clip.contains('0');
        let tag = get_str_opt(scope, el, "tagName")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let tabindex = el_get_attr(scope, el, "tabindex").unwrap_or_default();
        if clipped && (tabindex == "-1" || tag == "span" || tag == "div") {
            return false;
        }
    }
    true
}

struct CollectedItem<'s> {
    el: Local<'s, v8::Object>,
    owner_win: Local<'s, v8::Object>,
    owner_doc: Local<'s, v8::Object>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    frame_path: Vec<String>,
    shadow_path: Vec<String>,
    cross_origin: bool,
}

struct WalkCtx<'a, 's> {
    global: Local<'s, v8::Object>,
    top_href: String,
    top_origin: String,
    sel_v: Local<'s, v8::String>,
    click_nids: &'a HashSet<u64>,
    seen_els: Local<'s, v8::Set>,
    seen_roots: Local<'s, v8::Set>,
    collected: Vec<CollectedItem<'s>>,
}

#[derive(Clone, Copy)]
struct WalkPos {
    ox: f64,
    oy: f64,
    sx: f64,
    sy: f64,
    depth: usize,
    cross_origin: bool,
}

#[allow(clippy::too_many_arguments)]
fn walk_children<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: &mut WalkCtx<'_, 's>,
    cur_win: Local<'s, v8::Object>,
    cur_doc: Local<'s, v8::Object>,
    parent: Local<'_, v8::Object>,
    frame_path: &[String],
    shadow_path: &[String],
    pos: WalkPos,
) {
    if ctx.collected.len() >= MAX_STATE_ELEMENTS {
        return;
    }
    let Some(kids) = get_obj(scope, parent, "children") else {
        return;
    };
    let len = get_prop(scope, kids, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    for i in 0..len {
        if ctx.collected.len() >= MAX_STATE_ELEMENTS {
            break;
        }
        if let Some(child) = kids
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            walk_element(
                scope,
                ctx,
                cur_win,
                cur_doc,
                child,
                frame_path,
                shadow_path,
                pos,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_root<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: &mut WalkCtx<'_, 's>,
    cur_win: Local<'s, v8::Object>,
    cur_doc: Local<'s, v8::Object>,
    root: Local<'_, v8::Object>,
    frame_path: &[String],
    shadow_path: &[String],
    pos: WalkPos,
) {
    if pos.depth > MAX_NEST_DEPTH
        || ctx.seen_roots.has(scope, root.into()).unwrap_or(false)
        || ctx.collected.len() >= MAX_STATE_ELEMENTS
    {
        return;
    }
    let _ = ctx.seen_roots.add(scope, root.into());
    let nt = get_prop(scope, root, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 9 {
        if let Some(start) =
            get_obj(scope, root, "body").or_else(|| get_obj(scope, root, "documentElement"))
        {
            walk_element(
                scope,
                ctx,
                cur_win,
                cur_doc,
                start,
                frame_path,
                shadow_path,
                pos,
            );
        }
        return;
    }
    walk_children(
        scope,
        ctx,
        cur_win,
        cur_doc,
        root,
        frame_path,
        shadow_path,
        pos,
    );
}

#[allow(clippy::too_many_arguments)]
fn walk_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: &mut WalkCtx<'_, 's>,
    cur_win: Local<'s, v8::Object>,
    cur_doc: Local<'s, v8::Object>,
    el: Local<'s, v8::Object>,
    frame_path: &[String],
    shadow_path: &[String],
    pos: WalkPos,
) {
    if ctx.collected.len() >= MAX_STATE_ELEMENTS {
        return;
    }
    let nt = get_prop(scope, el, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt != 1 {
        return;
    }
    let cs = get_style(scope, ctx.global, cur_doc, el);
    if subtree_suppressed(scope, el, cs) {
        return;
    }

    let tag = get_str_opt(scope, el, "tagName")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !ctx.seen_els.has(scope, el.into()).unwrap_or(false)
        && is_interactive_el(scope, el, ctx.sel_v, ctx.click_nids)
    {
        let (bx, by, bw, bh) = call_method(scope, el, "getBoundingClientRect", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|r| {
                let g = |scope: &mut v8::PinScope<'_, '_>, k: &str| {
                    get_prop(scope, r, k)
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0)
                };
                (
                    g(scope, "x"),
                    g(scope, "y"),
                    g(scope, "width"),
                    g(scope, "height"),
                )
            })
            .unwrap_or((0.0, 0.0, 0.0, 0.0));
        if is_visibly_interactive(scope, el, cs, bw, bh) {
            let _ = ctx.seen_els.add(scope, el.into());
            ctx.collected.push(CollectedItem {
                el,
                owner_win: cur_win,
                owner_doc: cur_doc,
                x: pos.ox + bx * pos.sx,
                y: pos.oy + by * pos.sy,
                w: bw * pos.sx,
                h: bh * pos.sy,
                frame_path: frame_path.to_vec(),
                shadow_path: shadow_path.to_vec(),
                cross_origin: pos.cross_origin,
            });
        }
    }

    if tag == "iframe" || tag == "frame" {
        // Prefer the engine-private SOP-bypassing handle (`diting#iframeDoc`)
        // so cross-origin dialogs (e.g. e-commerce media/picker popups, CAPTCHA
        // frames) are exposed to host-privileged `/snapshot` & `/state` just
        // like screenshot compositing and mouse hit-testing.
        let idoc = {
            v8::tc_scope!(let tc, scope);
            let d = diting_webidl::get_iframe_doc(tc, el)
                .or_else(|| get_obj(tc, el, "contentDocument"));
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                None
            } else {
                d
            }
        };
        if let Some(idoc) = idoc
            && pos.depth < MAX_NEST_DEPTH
        {
            let same_origin = is_same_origin_frame(scope, &ctx.top_href, &ctx.top_origin, el, idoc);
            let (ir_left, ir_top, ir_w, ir_h) =
                call_method(scope, el, "getBoundingClientRect", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .map(|r| {
                        let g = |s: &mut v8::PinScope<'_, '_>, k: &str| {
                            get_prop(s, r, k)
                                .and_then(|v| v.number_value(s))
                                .filter(|v| v.is_finite())
                                .unwrap_or(0.0)
                        };
                        (
                            g(scope, "left"),
                            g(scope, "top"),
                            g(scope, "width"),
                            g(scope, "height"),
                        )
                    })
                    .unwrap_or((0.0, 0.0, 0.0, 0.0));
            let px_prop = |scope: &mut v8::PinScope<'_, '_>, k: &str| {
                cs.and_then(|c| get_str_opt(scope, c, k))
                    .map(|s| parse_js_px(&s))
                    .unwrap_or(0.0)
            };
            let bl = px_prop(scope, "borderLeftWidth");
            let bt = px_prop(scope, "borderTopWidth");
            let pl = px_prop(scope, "paddingLeft");
            let pt = px_prop(scope, "paddingTop");
            let ow = get_prop(scope, el, "offsetWidth")
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(0.0);
            let oh = get_prop(scope, el, "offsetHeight")
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(0.0);
            let local_sx = if ow > 0.0 && ir_w > 0.0 {
                (ir_w / ow).clamp(0.1, 4.0)
            } else {
                1.0
            };
            let local_sy = if oh > 0.0 && ir_h > 0.0 {
                (ir_h / oh).clamp(0.1, 4.0)
            } else {
                1.0
            };
            let child_win = diting_webidl::get_iframe_win(scope, el)
                .or_else(|| get_obj(scope, idoc, "defaultView"))
                .unwrap_or(cur_win);
            let mut next_fp = frame_path.to_vec();
            next_fp.push(node_desc(scope, el));
            walk_root(
                scope,
                ctx,
                child_win,
                idoc,
                idoc,
                &next_fp,
                shadow_path,
                WalkPos {
                    ox: pos.ox + (ir_left + (bl + pl) * local_sx) * pos.sx,
                    oy: pos.oy + (ir_top + (bt + pt) * local_sy) * pos.sy,
                    sx: (pos.sx * local_sx).clamp(0.1, 4.0),
                    sy: (pos.sy * local_sy).clamp(0.1, 4.0),
                    depth: pos.depth + 1,
                    cross_origin: pos.cross_origin || !same_origin,
                },
            );
        }
        return;
    }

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
    if let Some(sr) = sr
        && pos.depth < MAX_NEST_DEPTH
    {
        let mut next_sp = shadow_path.to_vec();
        next_sp.push(node_desc(scope, el));
        walk_root(
            scope,
            ctx,
            cur_win,
            cur_doc,
            sr,
            frame_path,
            &next_sp,
            WalkPos {
                depth: pos.depth + 1,
                ..pos
            },
        );
        return;
    }

    if tag == "slot" {
        let assigned_opt = {
            v8::tc_scope!(let tc, scope);
            let opts = v8::Object::new(tc);
            let fk =
                v8::String::new_from_utf8(tc, b"flatten", v8::NewStringType::Internalized).unwrap();
            let tv = v8::Boolean::new(tc, true);
            let _ = opts.set(tc, fk.into(), tv.into());
            let r = call_method(tc, el, "assignedNodes", &[opts.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                None
            } else {
                r
            }
        };
        let mut has_assigned_el = false;
        if let Some(assigned) = assigned_opt {
            let alen = get_prop(scope, assigned, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for s in 0..alen {
                if ctx.collected.len() >= MAX_STATE_ELEMENTS {
                    break;
                }
                if let Some(node) = assigned
                    .get_index(scope, s)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let nt = get_prop(scope, node, "nodeType")
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(0);
                    if nt == 1 {
                        has_assigned_el = true;
                        walk_element(
                            scope,
                            ctx,
                            cur_win,
                            cur_doc,
                            node,
                            frame_path,
                            shadow_path,
                            pos,
                        );
                    }
                }
            }
        }
        if !has_assigned_el {
            walk_children(
                scope,
                ctx,
                cur_win,
                cur_doc,
                el,
                frame_path,
                shadow_path,
                pos,
            );
        }
        return;
    }

    walk_children(
        scope,
        ctx,
        cur_win,
        cur_doc,
        el,
        frame_path,
        shadow_path,
        pos,
    );
}

#[allow(clippy::too_many_arguments)]
fn snapshot_name(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    role: &str,
    tag: &str,
    text: &str,
    label_cache: Local<'_, v8::Map>,
) -> String {
    let take100 = |s: &str| -> String { s.trim().chars().take(100).collect() };
    let (acc_name, _) = super::a11y::compute_accessible_name(
        scope,
        global,
        doc,
        el,
        role,
        false,
        Some(label_cache),
    );
    if !acc_name.is_empty() {
        return take100(&acc_name);
    }
    if tag == "input"
        && let Some(nm) = el_get_attr(scope, el, "name").filter(|s| !s.is_empty())
    {
        return take100(&nm);
    }
    if !text.is_empty() {
        return take100(text);
    }
    String::new()
}

impl JsRuntime {
    /// Walk the composed DOM (open Shadow DOM, `<slot>`, same-origin `<iframe>`),
    /// filter invisible/inert/`aria-hidden` nodes, redact password values, and
    /// return the indexed state JSON object directly via V8 APIs (zero JS).
    pub fn collect_interactive_state(&mut self, timeout: Duration) -> Result<Value, String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let result = self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return Err("state extraction: no document".to_string());
            };
            let loc = get_obj(tc, global, "location");
            let top_href = loc
                .and_then(|l| get_str_opt(tc, l, "href"))
                .unwrap_or_default();
            let top_origin = loc
                .and_then(|l| get_str_opt(tc, l, "origin"))
                .unwrap_or_else(|| "null".to_string());

            let mut click_nids: HashSet<u64> = HashSet::new();
            if let Some(reg) = get_obj(tc, global, "_eventRegistry")
                && let Some(keys) =
                    reg.get_own_property_names(tc, v8::GetPropertyNamesArgs::default())
            {
                for i in 0..keys.length() {
                    if let Some(k) = keys.get_index(tc, i)
                        && let Some(rec) = reg
                            .get(tc, k)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let has_click = get_obj(tc, rec, "click")
                            .and_then(|a| get_prop(tc, a, "length"))
                            .and_then(|v| v.uint32_value(tc))
                            .is_some_and(|n| n > 0);
                        if has_click && let Ok(nid) = k.to_rust_string_lossy(tc).parse::<u64>() {
                            click_nids.insert(nid);
                        }
                    }
                }
            }

            let sel_v = s_val(tc, INTERACTIVE_SELECTOR);
            let seen_els = v8::Set::new(tc);
            let seen_roots = v8::Set::new(tc);
            let mut ctx = WalkCtx {
                global,
                top_href: top_href.clone(),
                top_origin,
                sel_v,
                click_nids: &click_nids,
                seen_els,
                seen_roots,
                collected: Vec::new(),
            };
            walk_root(
                tc,
                &mut ctx,
                global,
                doc,
                doc,
                &[],
                &[],
                WalkPos {
                    ox: 0.0,
                    oy: 0.0,
                    sx: 1.0,
                    sy: 1.0,
                    depth: 0,
                    cross_origin: false,
                },
            );

            let mut elements: Vec<Value> = Vec::with_capacity(ctx.collected.len());
            let mut index_map = Map::new();
            let disabled_sel = s_val(tc, ":disabled");
            let mut label_caches: Vec<(Local<'_, v8::Object>, Local<'_, v8::Map>)> = Vec::new();

            for (idx, item) in ctx
                .collected
                .into_iter()
                .take(MAX_STATE_ELEMENTS)
                .enumerate()
            {
                let el = item.el;
                let text: String = get_str_opt(tc, el, "innerText")
                    .unwrap_or_default()
                    .trim()
                    .chars()
                    .take(100)
                    .collect();
                let tag_low = get_str_opt(tc, el, "tagName")
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let el_type = if tag_low == "input" {
                    el_get_attr(tc, el, "type")
                        .unwrap_or_else(|| "text".to_string())
                        .to_ascii_lowercase()
                } else {
                    String::new()
                };
                let is_password = tag_low == "input" && el_type == "password";
                let role = super::a11y::compute_role(tc, el);
                let label_cache = if let Some((_, m)) = label_caches
                    .iter()
                    .find(|(d, _)| d.same_value(item.owner_doc.into()))
                {
                    *m
                } else {
                    let m = v8::Map::new(tc);
                    label_caches.push((item.owner_doc, m));
                    m
                };
                let name = snapshot_name(
                    tc,
                    item.owner_win,
                    item.owner_doc,
                    el,
                    &role,
                    &tag_low,
                    &text,
                    label_cache,
                );

                let mut attrs = Map::new();
                for an in [
                    "id",
                    "class",
                    "href",
                    "type",
                    "name",
                    "value",
                    "placeholder",
                    "aria-label",
                    "title",
                    "src",
                    "alt",
                    "role",
                ] {
                    if is_password && an == "value" {
                        continue;
                    }
                    if let Some(v) = el_get_attr(tc, el, an) {
                        let clipped: String = v.chars().take(512).collect();
                        attrs.insert(an.to_string(), Value::String(clipped));
                    }
                }

                let mut info = Map::new();
                info.insert("index".into(), Value::from(idx as u64));
                info.insert("tag".into(), Value::String(tag_low.clone()));
                info.insert("text".into(), Value::String(text));
                info.insert("role".into(), Value::String(role));
                info.insert("name".into(), Value::String(name));
                info.insert("x".into(), Value::from(item.x.round() as i64));
                info.insert("y".into(), Value::from(item.y.round() as i64));
                info.insert("w".into(), Value::from(item.w.round() as i64));
                info.insert("h".into(), Value::from(item.h.round() as i64));
                if !item.shadow_path.is_empty() {
                    info.insert("shadowPath".into(), Value::from(item.shadow_path));
                }
                if !item.frame_path.is_empty() {
                    info.insert("framePath".into(), Value::from(item.frame_path));
                }
                if item.cross_origin {
                    info.insert("crossOrigin".into(), Value::Bool(true));
                }

                if tag_low == "input" && (el_type == "checkbox" || el_type == "radio") {
                    let is_checked = get_bool(tc, el, "checked");
                    info.insert("checked".into(), Value::Bool(is_checked));
                    if is_checked {
                        attrs.insert("checked".into(), Value::String("checked".into()));
                    }
                }
                let matches_disabled = {
                    v8::tc_scope!(let tc2, tc);
                    let m = call_method(tc2, el, "matches", &[disabled_sel.into()])
                        .is_some_and(|v| v.boolean_value(tc2));
                    if tc2.has_caught() {
                        diting_runtime::tc_reset_safe!(tc2);
                        false
                    } else {
                        m
                    }
                };
                let is_disabled = get_bool(tc, el, "disabled")
                    || matches_disabled
                    || el_get_attr(tc, el, "aria-disabled").as_deref() == Some("true");
                if is_disabled {
                    attrs.insert("disabled".into(), Value::String("disabled".into()));
                    info.insert("disabled".into(), Value::Bool(true));
                }
                if tag_low == "select" {
                    let sel_idx = get_prop(tc, el, "selectedIndex")
                        .and_then(|v| v.int32_value(tc))
                        .unwrap_or(-1);
                    if sel_idx >= 0
                        && let Some(opt) = get_obj(tc, el, "options")
                            .and_then(|opts| opts.get_index(tc, sel_idx as u32))
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let opt_val = el_get_attr(tc, opt, "value")
                            .or_else(|| get_str_opt(tc, opt, "textContent"))
                            .unwrap_or_default();
                        let opt_text: String = get_str_opt(tc, opt, "label")
                            .filter(|s| !s.is_empty())
                            .or_else(|| {
                                get_str_opt(tc, opt, "textContent").filter(|s| !s.is_empty())
                            })
                            .unwrap_or_else(|| opt_val.clone())
                            .trim()
                            .chars()
                            .take(80)
                            .collect();
                        let clipped_val: String = opt_val.trim().chars().take(40).collect();
                        attrs.insert("selected".into(), Value::String(clipped_val));
                        if !opt_text.is_empty() {
                            info.insert("selectedText".into(), Value::String(opt_text));
                        }
                    }
                }
                if matches!(tag_low.as_str(), "input" | "textarea" | "select") {
                    let raw_val = get_str_opt(tc, el, "value").unwrap_or_default();
                    if is_password {
                        info.insert(
                            "value".into(),
                            Value::String(if raw_val.is_empty() {
                                String::new()
                            } else {
                                "[redacted]".to_string()
                            }),
                        );
                    } else {
                        let clipped: String = raw_val.chars().take(200).collect();
                        info.insert("value".into(), Value::String(clipped));
                    }
                }
                info.insert("attrs".into(), Value::Object(attrs));
                if let Some(nid) = node_nid(tc, el) {
                    index_map.insert(idx.to_string(), Value::from(nid));
                }
                elements.push(Value::Object(info));
            }

            let title = get_str_opt(tc, doc, "title").unwrap_or_default();
            let vw = get_prop(tc, global, "innerWidth")
                .and_then(|v| v.int32_value(tc))
                .unwrap_or(0);
            let vh = get_prop(tc, global, "innerHeight")
                .and_then(|v| v.int32_value(tc))
                .unwrap_or(0);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            Ok(serde_json::json!({
                "url": top_href,
                "title": title,
                "viewport": { "w": vw, "h": vh },
                "elements": elements,
                "index_map": Value::Object(index_map),
            }))
        });
        let fired = self.disarm_watchdog(token);
        if fired {
            return Err("state extraction timed out".to_string());
        }
        result
    }
}
