//! Computed-style and `innerText` style JSON snapshots.
//! Split out of `dom_style.rs` (god-file ratchet) and extended with `var()`
//! substitution for unmodeled CSS properties (`background-attachment`,
//! `perspective-origin`, shorthands, etc.).

#[cfg(feature = "screenshot")]
use std::collections::HashMap;

#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};

#[cfg(feature = "screenshot")]
use super::cssom_value::{self, cb_inline_for, computed_style_value};
#[cfg(feature = "screenshot")]
use super::layout_run::{ensure_layout_run_needed, ensure_styles_needed};
#[cfg(feature = "screenshot")]
use super::JsState;

#[cfg(feature = "screenshot")]
fn contains_var_ci(s: &str) -> bool {
    s.as_bytes()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"var("))
}

#[cfg(feature = "screenshot")]
fn strip_important_tail(val: &str) -> (&str, bool) {
    let t = val.trim_end();
    if t.len() >= 10 && t[t.len() - 10..].eq_ignore_ascii_case("!important") {
        (t[..t.len() - 10].trim_end(), true)
    } else if let Some(bang) = t.rfind('!') {
        if t[bang + 1..].trim().eq_ignore_ascii_case("important") {
            return (t[..bang].trim_end(), true);
        }
        (val, false)
    } else {
        (val, false)
    }
}

#[cfg(feature = "screenshot")]
fn is_css_wide_keyword(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "initial" | "inherit" | "unset" | "revert" | "revert-layer"
    )
}

#[cfg(feature = "screenshot")]
fn normalize_unmodeled_var_value(prop: &str, raw: &str) -> Option<String> {
    let v = raw.trim();
    if v.is_empty() || is_css_wide_keyword(v) {
        return None;
    }
    match prop {
        "background-attachment" => {
            let parts: Vec<String> = v
                .split(',')
                .map(|p| p.trim().to_ascii_lowercase())
                .collect();
            if parts
                .iter()
                .all(|p| matches!(p.as_str(), "scroll" | "fixed" | "local"))
            {
                Some(parts.join(", "))
            } else {
                None
            }
        }
        "background-repeat" => {
            let low = v.to_ascii_lowercase();
            let toks: Vec<&str> = low.split_whitespace().collect();
            let ok = match toks.as_slice() {
                ["repeat" | "no-repeat" | "repeat-x" | "repeat-y" | "space" | "round"] => true,
                [a, b] => {
                    matches!(*a, "repeat" | "no-repeat" | "space" | "round")
                        && matches!(*b, "repeat" | "no-repeat" | "space" | "round")
                }
                _ => false,
            };
            ok.then(|| toks.join(" "))
        }
        "perspective-origin" => Some(v.to_string()),
        _ => {
            if diting_css::supports_declaration(prop, v) {
                Some(v.to_string())
            } else {
                None
            }
        }
    }
}

/// Apply `var()` substitution (and unmodeled-property resolution like
/// `background-attachment` / `perspective-origin`) from matched stylesheet
/// rules and inline `style` onto the computed-style JSON snapshot so
/// `getComputedStyle` resolves `var()` for every CSS property and never
/// leaks raw `"var(...)"`.
#[cfg(feature = "screenshot")]
fn is_valid_custom_name(name: &str) -> bool {
    name.len() > 2
        && name.starts_with("--")
        && !name.bytes().any(|b| {
            b.is_ascii_whitespace()
                || matches!(
                    b,
                    b'{' | b'}' | b'[' | b']' | b'(' | b')' | b';' | b',' | b':' | b'!'
                )
        })
}

#[cfg(feature = "screenshot")]
fn substitute_vars_unmodeled(
    value: &str,
    custom: &diting_css::CustomProps,
    depth: usize,
) -> Option<String> {
    if depth > 12 {
        return None;
    }
    if !contains_var_ci(value) {
        return Some(value.to_string());
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    loop {
        let Some(start) = rest
            .as_bytes()
            .windows(4)
            .position(|w| w.eq_ignore_ascii_case(b"var("))
        else {
            out.push_str(rest);
            break;
        };
        let bytes = rest.as_bytes();
        let mut stack = vec![b'('];
        let mut quote: Option<u8> = None;
        let mut comma_idx: Option<usize> = None;
        let mut i = start + 4;
        let mut end = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => {
                    if comma_idx.is_none() && stack.len() == 1 {
                        return None;
                    }
                    quote = Some(b);
                }
                b'(' | b'[' | b'{' => {
                    if comma_idx.is_none() && stack.len() == 1 {
                        return None;
                    }
                    stack.push(b);
                }
                b')' => {
                    if stack.last() != Some(&b'(') {
                        return None;
                    }
                    stack.pop();
                    if stack.is_empty() {
                        end = Some(i);
                        break;
                    }
                }
                b']' => {
                    if stack.last() != Some(&b'[') {
                        return None;
                    }
                    stack.pop();
                }
                b'}' => {
                    if stack.last() != Some(&b'{') {
                        return None;
                    }
                    stack.pop();
                }
                b',' if stack.len() == 1 && comma_idx.is_none() => comma_idx = Some(i),
                b';' | b'!' if stack.len() == 1 => return None,
                _ => {}
            }
            i += 1;
        }
        let (inner_end, next_off) = match end {
            Some(p) => (p, p + 1),
            None => {
                if stack.iter().any(|&d| d == b'[' || d == b'{') {
                    return None;
                }
                (bytes.len(), bytes.len())
            }
        };
        let (name_raw, fb_raw) = match comma_idx {
            Some(ci) => (&rest[start + 4..ci], Some(&rest[ci + 1..inner_end])),
            None => (&rest[start + 4..inner_end], None),
        };
        let name = name_raw.trim();
        if !is_valid_custom_name(name) {
            return None;
        }
        let repl = match custom
            .get(name)
            .and_then(|v| substitute_vars_unmodeled(v, custom, depth + 1))
        {
            Some(r) => r,
            None => {
                let f = fb_raw?;
                let ft = f.trim();
                let f_eff = if ft.is_empty() && !f.is_empty() {
                    " "
                } else {
                    ft
                };
                substitute_vars_unmodeled(f_eff, custom, depth + 1)?
            }
        };
        out.push_str(&rest[..start]);
        out.push_str(&repl);
        if out.len() > 64 * 1024 {
            return None;
        }
        rest = &rest[next_off..];
    }
    Some(out)
}

#[cfg(feature = "screenshot")]
fn populate_unmodeled_var_props(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    custom: &diting_css::CustomProps,
    obj: &mut serde_json::Map<String, serde_json::Value>,
) {
    let missing = diting_css::props::missing_initials(custom);
    let full_custom = if missing.is_empty() {
        custom.clone()
    } else {
        let mut c = custom.clone();
        c.extend(missing);
        c
    };
    let mut normal_unmodeled: HashMap<String, String> = HashMap::new();
    let mut important_unmodeled: HashMap<String, String> = HashMap::new();

    let mut collect_decls = |decls: &str| {
        if !contains_var_ci(decls)
            && !decls.to_ascii_lowercase().contains("background-attachment")
            && !decls.to_ascii_lowercase().contains("perspective-origin")
        {
            return;
        }
        for (prop, raw_val) in diting_css::split_declarations(decls) {
            if prop.starts_with("--") || obj.contains_key(&prop) {
                continue;
            }
            let (val_no_imp, is_imp) = strip_important_tail(&raw_val);
            let interested = contains_var_ci(val_no_imp)
                || matches!(
                    prop.as_str(),
                    "background-attachment" | "perspective-origin"
                );
            if !interested {
                continue;
            }
            let dst = if is_imp {
                &mut important_unmodeled
            } else {
                &mut normal_unmodeled
            };
            dst.insert(prop, val_no_imp.to_string());
        }
    };

    // 1. Matched stylesheet rules (from cached parsed sheet; fast scan only
    //    checking rules that mention var(/background-attachment/perspective-origin).
    let sheet_rules: Option<Vec<(String, String)>> = {
        let guard = gs.sheet_parse_cache.borrow();
        guard.as_ref().map(|(_, parsed)| {
            parsed
                .0
                .iter()
                .filter(|r| {
                    contains_var_ci(&r.declarations)
                        || r.declarations
                            .to_ascii_lowercase()
                            .contains("background-attachment")
                        || r.declarations
                            .to_ascii_lowercase()
                            .contains("perspective-origin")
                })
                .map(|r| (r.selector.clone(), r.declarations.clone()))
                .collect()
        })
    };
    if let Some(rules) = sheet_rules {
        for (sel, decls) in rules {
            if dom.matches_selector(nid, &sel).unwrap_or(false) {
                collect_decls(&decls);
            }
        }
    }

    // 2. Inline `style` attribute on top of normal rules.
    if let Some(inline) = dom
        .with_node(nid, |n| n.get_attribute("style").map(str::to_string))
        .flatten()
    {
        collect_decls(&inline);
    }

    for (prop, val) in important_unmodeled {
        normal_unmodeled.insert(prop, val);
    }

    for (prop, raw_val) in normal_unmodeled {
        if obj.contains_key(&prop) {
            continue;
        }
        let resolved = if contains_var_ci(&raw_val) {
            match substitute_vars_unmodeled(&raw_val, &full_custom, 0) {
                Some(sub) => sub,
                None => continue, // IACVT -> fall back to initial/inherited default
            }
        } else {
            raw_val
        };
        if let Some(norm) = normalize_unmodeled_var_value(&prop, &resolved) {
            obj.insert(prop, serde_json::Value::String(norm));
        }
    }
}

/// Cascaded computed values for one element as a single JSON object.
#[cfg(feature = "screenshot")]
pub(super) fn computed_style_snapshot_json(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    arg2: &str,
) -> String {
    let (pseudo_raw, vp_override) = match arg2.split_once("|vp=") {
        Some((p, vp)) => (p, Some(vp)),
        None => (arg2, None),
    };
    let pseudo_kind = match pseudo_raw.trim().to_ascii_lowercase().as_str() {
        "" => 0u8,
        "::before" | ":before" => 1,
        "::after" | ":after" => 2,
        _ => 3,
    };
    let cssom_tag = dom
        .with_node(nid, |n| {
            n.as_element()
                .map(|e| e.local.as_str().to_ascii_lowercase())
        })
        .flatten();
    let mut tree_root = nid;
    while let Some(p) = dom.get_node(tree_root).and_then(|n| n.parent) {
        tree_root = p;
    }
    // Shadow-DOM nodes stop at their ShadowRoot (`parent == None`) even though
    // `dom.is_connected(nid)` is true — only treat orphan iframe subtrees (which
    // also pass `|vp=w,h` from `computed_style_d1q.rs`) as iframe nodes.
    let is_iframe_node =
        vp_override.is_some() && !dom.is_connected(nid) && tree_root != dom.document();
    let epoch = dom.layout_epoch();
    let (viewport, style_and_cb) = if is_iframe_node {
        let (vw, vh) = vp_override
            .map(super::layout_run::parse_iframe_viewport)
            .unwrap_or((300.0, 150.0));
        let run = super::layout_run::iframe_layout_run(gs, dom, tree_root, vw, vh);
        let (rects, _, styles, _, local_geom, _, _) = &*run;
        let style = styles.get(&nid).cloned();
        let cb = cb_inline_for(dom, rects, styles, nid, 8);
        let cb_block = cssom_value::content_block_for(dom, rects, styles, nid, 8);
        let sticky_port = super::layout_run::sticky_scrollport(dom, rects, styles, nid, (vw, vh));
        let origin_box = local_geom.get(&nid).map(|(b, _)| (b[2], b[3]));
        let placed = match (
            local_geom.get(&nid).map(|(b, _)| *b),
            cssom_value::cb_pad_box(dom, rects, styles, nid, (vw, vh)),
        ) {
            (Some(border), Some(cb_box)) => Some(cssom_value::PlacedBox { border, cb: cb_box }),
            _ => None,
        };
        (
            (vw, vh),
            style.map(|s| (s, cb, cb_block, origin_box, placed, sticky_port)),
        )
    } else {
        ensure_layout_run_needed(gs, dom, epoch, Some(nid));
        let vp = gs.viewport;
        let res = if gs.layout_policy.uses_real_layout() {
            gs.layout_cache.borrow().as_ref().and_then(|(e, r)| {
                if *e != epoch {
                    return None;
                }
                let (rects, _, styles, _, local_geom, _, _) = r;
                let style = styles.get(&nid).cloned();
                let cb = cb_inline_for(dom, rects, styles, nid, 8);
                let cb_block = cssom_value::content_block_for(dom, rects, styles, nid, 8);
                let sticky_port = super::layout_run::sticky_scrollport(dom, rects, styles, nid, vp);
                let origin_box = local_geom.get(&nid).map(|(b, _)| (b[2], b[3]));
                let placed = match (
                    local_geom.get(&nid).map(|(b, _)| *b),
                    cssom_value::cb_pad_box(dom, rects, styles, nid, vp),
                ) {
                    (Some(border), Some(cb_box)) => {
                        Some(cssom_value::PlacedBox { border, cb: cb_box })
                    }
                    _ => None,
                };
                style.map(|s| (s, cb, cb_block, origin_box, placed, sticky_port))
            })
        } else {
            gs.style_cache.borrow().as_ref().and_then(|(e, styles)| {
                if *e != epoch {
                    return None;
                }
                styles
                    .get(&nid)
                    .cloned()
                    .map(|s| (s, None, None, None, None, vp))
            })
        };
        (vp, res)
    };
    match style_and_cb {
        Some((s, cb, cb_block, origin_box, placed, sticky_port)) => {
            let pseudo_style = match pseudo_kind {
                1 => s.pseudos.as_ref().and_then(|p| p.before.as_ref()).cloned(),
                2 => s.pseudos.as_ref().and_then(|p| p.after.as_ref()).cloned(),
                _ => None,
            };
            let z = if s.zoom_accum.is_finite() && s.zoom_accum > 0.0 {
                s.zoom_accum
            } else {
                1.0
            };
            let has_zoom = (z - 1.0).abs() > 1e-6;
            let inv_z = if has_zoom { 1.0 / z } else { 1.0 };
            let (mut target, tag) = match pseudo_style {
                Some(ps) => (ps, None),
                None if pseudo_kind == 0 => (s, cssom_tag),
                None => (diting_css::ComputedStyle::default(), None),
            };
            if has_zoom {
                diting_css::scale_computed_px(&mut target, inv_z);
            }
            let cb_uz = cb.map(|v| v * inv_z);
            let cb_block_uz = cb_block.map(|v| v * inv_z);
            let origin_box_uz = origin_box.map(|(w, h)| (w * inv_z, h * inv_z));
            let placed_uz = placed.map(|p| cssom_value::PlacedBox {
                border: [
                    p.border[0] * inv_z,
                    p.border[1] * inv_z,
                    p.border[2] * inv_z,
                    p.border[3] * inv_z,
                ],
                cb: [
                    p.cb[0] * inv_z,
                    p.cb[1] * inv_z,
                    p.cb[2] * inv_z,
                    p.cb[3] * inv_z,
                ],
            });
            let sticky_port_uz = (sticky_port.0 * inv_z, sticky_port.1 * inv_z);
            let mut obj = serde_json::Map::with_capacity(
                cssom_value::COMPUTED_STYLE_PROPS.len() + target.custom.len(),
            );
            for prop in cssom_value::COMPUTED_STYLE_PROPS {
                if let Some(v) = computed_style_value(&target, prop, tag.as_deref(), cb_uz) {
                    obj.insert((*prop).to_string(), serde_json::Value::String(v));
                }
            }
            for (k, v) in target.custom.iter() {
                obj.insert(k.clone(), serde_json::Value::String(v.clone()));
            }
            if !is_iframe_node {
                let fctx = diting_css::FontCtx {
                    own: target.font_size.unwrap_or(16.0),
                    root: 16.0,
                    viewport_w: viewport.0,
                    viewport_h: viewport.1,
                };
                for (k, v) in diting_css::props::missing_initials_with_fonts(&target.custom, &fctx)
                {
                    obj.insert(k, serde_json::Value::String(v));
                }
            }
            if pseudo_kind == 0 && has_zoom {
                obj.insert(
                    "_zoom_accum".to_string(),
                    serde_json::Value::String(z.to_string()),
                );
            }
            if pseudo_kind == 0 {
                let used = cssom_value::used_geometry(
                    &target,
                    cb_uz,
                    cb_block_uz,
                    origin_box_uz,
                    placed_uz.as_ref(),
                    sticky_port_uz,
                );
                if let Some(origin) = used.transform_origin {
                    obj.insert(
                        "transform-origin".to_string(),
                        serde_json::Value::String(origin),
                    );
                }
                for (name, value) in [
                    ("left", used.left),
                    ("top", used.top),
                    ("right", used.right),
                    ("bottom", used.bottom),
                ] {
                    obj.insert(name.to_string(), serde_json::Value::String(value));
                }
                if target.display == Some(diting_css::Display::Grid) {
                    let tracks = gs
                        .geometry_cache
                        .borrow()
                        .as_ref()
                        .and_then(|(e, solved, _)| {
                            if *e == epoch {
                                solved.used_grid_templates(nid)
                            } else {
                                None
                            }
                        });
                    if let Some((rows, cols)) = tracks {
                        obj.insert(
                            "grid-template-rows".to_string(),
                            serde_json::Value::String(rows),
                        );
                        obj.insert(
                            "grid-template-columns".to_string(),
                            serde_json::Value::String(cols),
                        );
                    }
                }
                populate_unmodeled_var_props(gs, dom, nid, &target.custom, &mut obj);
            }
            serde_json::Value::Object(obj).to_string()
        }
        None => "null".into(),
    }
}

/// `display` / `white-space` / `text-transform` for one element, as a small JSON object.
#[cfg(feature = "screenshot")]
pub(super) fn inner_text_style_json(gs: &JsState, dom: &DomTree, nid: NodeId) -> String {
    let cssom_tag = dom
        .with_node(nid, |n| {
            n.as_element()
                .map(|e| e.local.as_str().to_ascii_lowercase())
        })
        .flatten();
    let epoch = dom.layout_epoch();
    ensure_styles_needed(gs, dom, epoch, Some(nid));
    let style =
        gs.layout_cache
            .borrow()
            .as_ref()
            .and_then(|(e, run)| (*e == epoch).then(|| run.2.get(&nid).cloned()).flatten())
            .or_else(|| {
                gs.style_cache.borrow().as_ref().and_then(|(e, styles)| {
                    (*e == epoch).then(|| styles.get(&nid).cloned()).flatten()
                })
            });
    let Some(style) = style else {
        return "null".into();
    };
    let live_inline = gs.layout_burst_borrowed.get();
    let mut obj = serde_json::Map::with_capacity(3);
    for prop in ["display", "white-space", "text-transform"] {
        if prop == "display" && live_inline {
            if let Some(d) = super::mock_box::inline_display_override(dom, nid) {
                obj.insert("display".to_string(), serde_json::Value::String(d));
                continue;
            }
        }
        if let Some(v) = computed_style_value(&style, prop, cssom_tag.as_deref(), None) {
            obj.insert((*prop).to_string(), serde_json::Value::String(v));
        }
    }
    serde_json::Value::Object(obj).to_string()
}
