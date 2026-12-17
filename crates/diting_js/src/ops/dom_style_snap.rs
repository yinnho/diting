//! Computed-style and `innerText` style JSON snapshots.
//! Split out of `dom_style.rs` (god-file ratchet) and extended with `var()`
//! substitution for unmodeled CSS properties (`background-attachment`,
//! `perspective-origin`, shorthands, etc.).

#[cfg(feature = "screenshot")]
use std::collections::HashMap;
#[cfg(feature = "screenshot")]
use std::sync::Arc;

#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};
use diting_ops::diting_op;
use diting_runtime::state::OpState;

#[cfg(feature = "screenshot")]
use super::cssom_value::{self, cb_inline_for, computed_style_value};
#[cfg(feature = "screenshot")]
use super::layout_run::{ensure_layout_run_needed, ensure_styles_needed};
#[cfg(feature = "screenshot")]
use super::state::CachedUnmodeledVarRule;
#[cfg(feature = "screenshot")]
use super::{JsState, SharedState};

#[cfg(feature = "screenshot")]
fn contains_ascii_ci(haystack: &str, needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle_lower.len())
        .any(|w| w.eq_ignore_ascii_case(needle_lower))
}

#[cfg(feature = "screenshot")]
fn contains_var_ci(s: &str) -> bool {
    contains_ascii_ci(s, b"var(")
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
fn cached_unmodeled_var_rules(gs: &JsState) -> Option<Arc<Vec<CachedUnmodeledVarRule>>> {
    let sheet_key = gs.sheet_parse_cache.borrow().as_ref().map(|(k, _)| *k)?;
    if let Some(hit) = gs
        .var_rules_cache
        .borrow()
        .as_ref()
        .and_then(|(k, arc)| (*k == sheet_key).then(|| Arc::clone(arc)))
    {
        return Some(hit);
    }
    let built: Vec<CachedUnmodeledVarRule> = {
        let guard = gs.sheet_parse_cache.borrow();
        let (_, parsed) = guard.as_ref()?;
        let mut out = Vec::new();
        for r in &parsed.0 {
            if !contains_var_ci(&r.declarations)
                && !contains_ascii_ci(&r.declarations, b"background-attachment")
                && !contains_ascii_ci(&r.declarations, b"perspective-origin")
            {
                continue;
            }
            let mut decls = Vec::new();
            for (prop, raw_val) in diting_css::split_declarations(&r.declarations) {
                if prop.starts_with("--") {
                    continue;
                }
                let (val_no_imp, is_imp) = strip_important_tail(&raw_val);
                if contains_var_ci(val_no_imp)
                    || matches!(
                        prop.as_str(),
                        "background-attachment" | "perspective-origin"
                    )
                {
                    decls.push((prop, val_no_imp.to_string(), is_imp));
                }
            }
            if !decls.is_empty() {
                out.push((r.selector.clone(), decls));
            }
        }
        out
    };
    let arc = Arc::new(built);
    *gs.var_rules_cache.borrow_mut() = Some((sheet_key, Arc::clone(&arc)));
    Some(arc)
}

#[cfg(feature = "screenshot")]
fn populate_unmodeled_var_props(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    custom: &diting_css::CustomProps,
    obj: &mut serde_json::Map<String, serde_json::Value>,
) {
    let mut normal_unmodeled: HashMap<String, String> = HashMap::new();
    let mut important_unmodeled: HashMap<String, String> = HashMap::new();

    // 1. Matched stylesheet rules from the per-sheet-epoch cached Arc (zero
    //    cloning of rules or declarations across getComputedStyle calls).
    //    Skip selector matching entirely when every declaration in the rule is
    //    already populated in `obj` (modeled properties like `color`/`padding`
    //    account for >95% of `var()` rules on modern SPAs).
    if let Some(rules) = cached_unmodeled_var_rules(gs) {
        for (sel, decls) in rules.iter() {
            if decls.iter().all(|(prop, _, _)| obj.contains_key(prop)) {
                continue;
            }
            if dom.matches_selector(nid, sel).unwrap_or(false) {
                for (prop, val_no_imp, is_imp) in decls {
                    if obj.contains_key(prop) {
                        continue;
                    }
                    let dst = if *is_imp {
                        &mut important_unmodeled
                    } else {
                        &mut normal_unmodeled
                    };
                    dst.insert(prop.clone(), val_no_imp.clone());
                }
            }
        }
    }

    // 2. Inline `style` attribute on top of normal rules.
    if let Some(inline) = dom
        .with_node(nid, |n| n.get_attribute("style").map(str::to_string))
        .flatten()
    {
        if contains_var_ci(&inline)
            || contains_ascii_ci(&inline, b"background-attachment")
            || contains_ascii_ci(&inline, b"perspective-origin")
        {
            for (prop, raw_val) in diting_css::split_declarations(&inline) {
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
        }
    }

    for (prop, val) in important_unmodeled {
        normal_unmodeled.insert(prop, val);
    }

    if normal_unmodeled.is_empty() {
        return;
    }

    let mut full_custom: Option<diting_css::CustomProps> = None;
    for (prop, raw_val) in normal_unmodeled {
        if obj.contains_key(&prop) {
            continue;
        }
        let resolved = if contains_var_ci(&raw_val) {
            let custom_ref = full_custom.get_or_insert_with(|| {
                let missing = diting_css::props::missing_initials(custom);
                if missing.is_empty() {
                    custom.clone()
                } else {
                    let mut c = custom.clone();
                    c.extend(missing);
                    c
                }
            });
            match substitute_vars_unmodeled(&raw_val, custom_ref, 0) {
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

#[cfg(feature = "screenshot")]
fn parse_pseudo_and_vp(arg2: &str) -> (u8, Option<&str>) {
    let (pseudo_kind, vp_override, _) = parse_pseudo_vp_and_mode(arg2);
    (pseudo_kind, vp_override)
}

#[cfg(feature = "screenshot")]
fn parse_pseudo_vp_and_mode(arg2: &str) -> (u8, Option<&str>, bool) {
    let (rest, style_only) = match arg2.strip_suffix("|style_only") {
        Some(r) => (r, true),
        None => (arg2, false),
    };
    let (pseudo_raw, vp_override) = match rest.split_once("|vp=") {
        Some((p, vp)) => (p, Some(vp)),
        None => (rest, None),
    };
    let pseudo_kind = match pseudo_raw.trim().to_ascii_lowercase().as_str() {
        "" => 0u8,
        "::before" | ":before" => 1,
        "::after" | ":after" => 2,
        _ => 3,
    };
    (pseudo_kind, vp_override, style_only)
}

#[cfg(feature = "screenshot")]
fn is_iframe_subtree(dom: &DomTree, nid: NodeId, vp_override: Option<&str>) -> (NodeId, bool) {
    let mut tree_root = nid;
    while let Some(p) = dom.get_node(tree_root).and_then(|n| n.parent) {
        tree_root = p;
    }
    // Shadow-DOM nodes stop at their ShadowRoot (`parent == None`) even though
    // `dom.is_connected(nid)` is true — only treat orphan iframe subtrees (which
    // also pass `|vp=w,h` from `computed_style_d1q.rs`) as iframe nodes.
    let is_iframe = vp_override.is_some() && !dom.is_connected(nid) && tree_root != dom.document();
    (tree_root, is_iframe)
}

#[cfg(feature = "screenshot")]
fn resolve_custom_prop_value(
    custom: &diting_css::CustomProps,
    prop: &str,
    fctx: &diting_css::FontCtx,
    is_iframe_node: bool,
) -> Option<String> {
    if let Some(v) = custom.get(prop) {
        return Some(v.clone());
    }
    if !is_iframe_node {
        return diting_css::props::initial_with_fonts(prop, fctx);
    }
    None
}

#[cfg(feature = "screenshot")]
fn extract_custom_from_style(
    s: &diting_css::ComputedStyle,
    pseudo_kind: u8,
    viewport: (f32, f32),
) -> (diting_css::CustomProps, diting_css::FontCtx) {
    let z = if s.zoom_accum.is_finite() && s.zoom_accum > 0.0 {
        s.zoom_accum
    } else {
        1.0
    };
    let inv_z = if (z - 1.0).abs() > 1e-6 { 1.0 / z } else { 1.0 };
    let (custom, font_size) = match pseudo_kind {
        1 => match s.pseudos.as_ref().and_then(|p| p.before.as_ref()) {
            Some(ps) => (ps.custom.clone(), ps.font_size),
            None => (diting_css::CustomProps::new(), None),
        },
        2 => match s.pseudos.as_ref().and_then(|p| p.after.as_ref()) {
            Some(ps) => (ps.custom.clone(), ps.font_size),
            None => (diting_css::CustomProps::new(), None),
        },
        0 => (s.custom.clone(), s.font_size),
        _ => (diting_css::CustomProps::new(), None),
    };
    let fctx = diting_css::FontCtx {
        own: font_size.map_or(16.0, |fs| fs * inv_z),
        root: 16.0,
        viewport_w: viewport.0,
        viewport_h: viewport.1,
    };
    (custom, fctx)
}

#[cfg(feature = "screenshot")]
fn resolve_custom_context(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    arg2: &str,
) -> Option<(diting_css::CustomProps, diting_css::FontCtx, bool)> {
    let (pseudo_kind, vp_override) = parse_pseudo_and_vp(arg2);
    let (tree_root, is_iframe_node) = is_iframe_subtree(dom, nid, vp_override);
    if is_iframe_node {
        let (vw, vh) = vp_override
            .map(super::layout_run::parse_iframe_viewport)
            .unwrap_or((300.0, 150.0));
        let run = super::layout_run::iframe_layout_run(gs, dom, tree_root, vw, vh);
        let style = run.2.get(&nid)?;
        let (custom, fctx) = extract_custom_from_style(style, pseudo_kind, (vw, vh));
        return Some((custom, fctx, true));
    }
    let epoch = dom.layout_epoch();
    ensure_styles_needed(gs, dom, epoch, Some(nid));
    let vp = gs.viewport;
    let found = gs
        .layout_cache
        .borrow()
        .as_ref()
        .and_then(|(e, run)| {
            (*e == epoch)
                .then(|| {
                    run.2
                        .get(&nid)
                        .map(|s| extract_custom_from_style(s, pseudo_kind, vp))
                })
                .flatten()
        })
        .or_else(|| {
            gs.style_cache.borrow().as_ref().and_then(|(e, styles)| {
                (*e == epoch)
                    .then(|| {
                        styles
                            .get(&nid)
                            .map(|s| extract_custom_from_style(s, pseudo_kind, vp))
                    })
                    .flatten()
            })
        })?;
    Some((found.0, found.1, false))
}

#[cfg(feature = "screenshot")]
fn enter_session_props(gs: &JsState, is_iframe_node: bool) -> diting_css::props::PropsScopeGuard {
    if is_iframe_node {
        return diting_css::props::PropsScopeGuard::enter(None, &[]);
    }
    let sheet_snap = gs
        .sheet_parse_cache
        .borrow()
        .as_ref()
        .map(|(_, p)| p.3.clone());
    let reg_props = gs.registered_props.borrow().clone();
    diting_css::props::PropsScopeGuard::enter(sheet_snap.as_ref(), &reg_props)
}

#[cfg(feature = "screenshot")]
fn custom_prop_lookup(gs: &JsState, dom: &DomTree, nid: NodeId, arg2: &str, prop: &str) -> String {
    let Some((custom, fctx, is_iframe_node)) = resolve_custom_context(gs, dom, nid, arg2) else {
        return String::new();
    };
    if let Some(v) = custom.get(prop) {
        return v.clone();
    }
    if is_iframe_node {
        return String::new();
    }
    let _guard = enter_session_props(gs, false);
    diting_css::props::initial_with_fonts(prop, &fctx).unwrap_or_default()
}

#[cfg(feature = "screenshot")]
fn custom_props_all_json(gs: &JsState, dom: &DomTree, nid: NodeId, arg2: &str) -> String {
    let Some((custom, fctx, is_iframe_node)) = resolve_custom_context(gs, dom, nid, arg2) else {
        return "{}".to_string();
    };
    let mut obj = serde_json::Map::new();
    for (k, v) in custom.iter() {
        obj.insert(k.clone(), serde_json::Value::String(v.clone()));
    }
    if !is_iframe_node {
        let _guard = enter_session_props(gs, false);
        for (k, v) in diting_css::props::missing_initials_with_fonts(&custom, &fctx) {
            obj.insert(k, serde_json::Value::String(v));
        }
    }
    serde_json::Value::Object(obj).to_string()
}

/// Fast single-property lookup for `getComputedStyle(el).getPropertyValue('--*')`
/// without serializing all inherited `--*` custom properties into the base JSON
/// snapshot.
#[diting_op]
#[string]
pub(super) fn op_dom_custom_prop(
    state: &OpState,
    nid: u32,
    #[string] pseudo: String,
    #[string] prop: String,
) -> String {
    #[cfg(feature = "screenshot")]
    {
        if !prop.starts_with("--") {
            return String::new();
        }
        let Some(shared) = state.try_borrow::<SharedState>().cloned() else {
            return String::new();
        };
        let gs = shared.borrow();
        let Some(dom) = gs.dom.as_ref() else {
            return String::new();
        };
        let id = NodeId::new(nid);
        if !dom.has_node(id) {
            return String::new();
        }
        custom_prop_lookup(&gs, dom, id, &pseudo, &prop)
    }
    #[cfg(not(feature = "screenshot"))]
    {
        let _ = (state, nid, pseudo, prop);
        String::new()
    }
}

/// Lazy full custom-property JSON map (`{ "--k": "v", ... }`) invoked only
/// when JS enumerates a `CSSStyleDeclaration` (`.length`, `.item(i)`,
/// `ownKeys`, `i in cs`).
#[diting_op]
#[string]
pub(super) fn op_dom_custom_props_all(
    state: &OpState,
    nid: u32,
    #[string] pseudo: String,
) -> String {
    #[cfg(feature = "screenshot")]
    {
        let Some(shared) = state.try_borrow::<SharedState>().cloned() else {
            return "{}".to_string();
        };
        let gs = shared.borrow();
        let Some(dom) = gs.dom.as_ref() else {
            return "{}".to_string();
        };
        let id = NodeId::new(nid);
        if !dom.has_node(id) {
            return "{}".to_string();
        }
        custom_props_all_json(&gs, dom, id, &pseudo)
    }
    #[cfg(not(feature = "screenshot"))]
    {
        let _ = (state, nid, pseudo);
        "{}".to_string()
    }
}

/// Cascaded computed values for one element as a single JSON object.
/// Omits bulk inherited `--*` custom properties (resolved lazily via
/// `op_dom_custom_prop` / `op_dom_custom_props_all`).
#[cfg(feature = "screenshot")]
pub(super) fn computed_style_snapshot_json(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    arg2: &str,
) -> String {
    let (pseudo_kind, vp_override, style_only) = parse_pseudo_vp_and_mode(arg2);
    let cssom_tag = dom
        .with_node(nid, |n| {
            n.as_element()
                .map(|e| e.local.as_str().to_ascii_lowercase())
        })
        .flatten();
    let (tree_root, is_iframe_node) = is_iframe_subtree(dom, nid, vp_override);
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
        let vp = gs.viewport;
        let mut use_layout = !style_only;
        if gs.layout_policy.uses_real_layout() {
            let layout_fresh = gs
                .layout_cache
                .borrow()
                .as_ref()
                .is_some_and(|(e, _)| *e == epoch)
                && !gs.layout_burst_borrowed.get();
            if style_only && !layout_fresh {
                ensure_styles_needed(gs, dom, epoch, Some(nid));
                // `@container` rules can alter non-layout properties (`color`,
                // `display`, ...) for descendants of a `container-type != normal`
                // ancestor. Upgrade to layout ONLY when the parsed stylesheet
                // actually has `@container` rules and `nid` has a container ancestor.
                let has_containers = gs
                    .sheet_parse_cache
                    .borrow()
                    .as_ref()
                    .is_some_and(|(_, parsed)| !parsed.2.is_empty());
                if has_containers {
                    let inside_container = {
                        let guard = gs.style_cache.borrow();
                        guard.as_ref().is_some_and(|(e, styles)| {
                            if *e != epoch {
                                return false;
                            }
                            let mut cur = super::layout_run::flat_parent(dom, nid);
                            while let Some(anc) = cur {
                                if styles.get(&anc).is_some_and(|cs| {
                                    cs.container_type != diting_css::ContainerType::Normal
                                }) {
                                    return true;
                                }
                                cur = super::layout_run::flat_parent(dom, anc);
                            }
                            false
                        })
                    };
                    if inside_container {
                        use_layout = true;
                    }
                }
            }
            if layout_fresh || use_layout {
                ensure_layout_run_needed(gs, dom, epoch, Some(nid));
            }
        } else {
            ensure_styles_needed(gs, dom, epoch, Some(nid));
        }
        let res = if gs.layout_policy.uses_real_layout() {
            gs.layout_cache
                .borrow()
                .as_ref()
                .and_then(|(e, r)| {
                    if *e != epoch {
                        return None;
                    }
                    let (rects, _, styles, _, local_geom, _, _) = r;
                    let style = styles.get(&nid).cloned();
                    let cb = cb_inline_for(dom, rects, styles, nid, 8);
                    let cb_block = cssom_value::content_block_for(dom, rects, styles, nid, 8);
                    let sticky_port =
                        super::layout_run::sticky_scrollport(dom, rects, styles, nid, vp);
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
                .or_else(|| {
                    gs.style_cache.borrow().as_ref().and_then(|(e, styles)| {
                        if *e != epoch {
                            return None;
                        }
                        styles
                            .get(&nid)
                            .cloned()
                            .map(|s| (s, None, None, None, None, vp))
                    })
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
            let mut obj =
                serde_json::Map::with_capacity(cssom_value::COMPUTED_STYLE_PROPS.len() + 8);
            for prop in cssom_value::COMPUTED_STYLE_PROPS {
                if let Some(v) = computed_style_value(&target, prop, tag.as_deref(), cb_uz) {
                    obj.insert((*prop).to_string(), serde_json::Value::String(v));
                }
            }
            if pseudo_kind == 0 && has_zoom {
                obj.insert(
                    "_zoom_accum".to_string(),
                    serde_json::Value::String(z.to_string()),
                );
            }
            if pseudo_kind == 0 {
                let _props_guard = enter_session_props(gs, is_iframe_node);
                if let Some(tr) = target.transition.as_ref() {
                    if tr.duration.max(0.0) + tr.delay > 0.0 {
                        let fctx = diting_css::FontCtx {
                            own: target.font_size.unwrap_or(16.0),
                            root: 16.0,
                            viewport_w: viewport.0,
                            viewport_h: viewport.1,
                        };
                        match tr.property.as_deref() {
                            Some(p) if p.starts_with("--") => {
                                if let Some(v) = resolve_custom_prop_value(
                                    &target.custom,
                                    p,
                                    &fctx,
                                    is_iframe_node,
                                ) {
                                    obj.insert(p.to_string(), serde_json::Value::String(v));
                                }
                            }
                            None => {
                                for p in diting_css::props::registered_prop_names() {
                                    if p.starts_with("--") {
                                        if let Some(v) = resolve_custom_prop_value(
                                            &target.custom,
                                            &p,
                                            &fctx,
                                            is_iframe_node,
                                        ) {
                                            obj.insert(p, serde_json::Value::String(v));
                                        }
                                    }
                                }
                                if tr.behavior_allow_discrete && target.custom.len() <= 64 {
                                    for (k, v) in target.custom.iter() {
                                        obj.entry(k.clone()).or_insert_with(|| {
                                            serde_json::Value::String(v.clone())
                                        });
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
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

/// Lightweight accumulated CSS `zoom` factor for one element (for
/// `Element.currentCSSZoom` and `IntersectionObserver` clipping) without
/// building the full `computed_style` JSON snapshot.
#[cfg(feature = "screenshot")]
pub(super) fn css_zoom_str(gs: &JsState, dom: &DomTree, nid: NodeId) -> String {
    let epoch = dom.layout_epoch();
    ensure_styles_needed(gs, dom, epoch, Some(nid));
    let zoom = gs
        .layout_cache
        .borrow()
        .as_ref()
        .and_then(|(e, run)| {
            (*e == epoch)
                .then(|| run.2.get(&nid).map(|s| s.zoom_accum))
                .flatten()
        })
        .or_else(|| {
            gs.style_cache.borrow().as_ref().and_then(|(e, styles)| {
                (*e == epoch)
                    .then(|| styles.get(&nid).map(|s| s.zoom_accum))
                    .flatten()
            })
        });
    match zoom {
        Some(z) if z.is_finite() && z > 0.0 && (z - 1.0).abs() > 1e-6 => z.to_string(),
        _ => "1".to_string(),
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

#[cfg(all(test, feature = "screenshot"))]
mod tests {
    use super::*;
    use crate::runtime::JsRuntime;

    #[test]
    fn computed_style_snapshot_omits_custom_props_and_lazy_ops_resolve_them() {
        let dom = diting_dom::parse_html(
            r#"<!doctype html><html><head><style>
                :root { --a: 10px; --b: rgb(1, 2, 3); --c: var(--a); }
                #x { color: var(--b); background-attachment: var(--att); --att: fixed; }
                #x::before { content: "hi"; --p: 42px; }
            </style></head><body><div id="x"></div></body></html>"#,
        );
        let nid = dom.query_selector("#x").unwrap().unwrap();
        let gs = JsState::new();

        let snap_raw = computed_style_snapshot_json(&gs, &dom, nid, "");
        let snap: serde_json::Value = serde_json::from_str(&snap_raw).unwrap();
        assert_eq!(snap["color"], "rgb(1, 2, 3)");
        assert_eq!(snap["background-attachment"], "fixed");
        assert!(snap.get("--a").is_none(), "base snapshot must omit --a");
        assert!(snap.get("--b").is_none(), "base snapshot must omit --b");
        assert!(snap.get("--att").is_none(), "base snapshot must omit --att");

        assert_eq!(custom_prop_lookup(&gs, &dom, nid, "", "--a"), "10px");
        assert_eq!(
            custom_prop_lookup(&gs, &dom, nid, "", "--b"),
            "rgb(1, 2, 3)"
        );
        assert_eq!(custom_prop_lookup(&gs, &dom, nid, "", "--c"), "10px");
        assert_eq!(custom_prop_lookup(&gs, &dom, nid, "", "--att"), "fixed");
        assert_eq!(custom_prop_lookup(&gs, &dom, nid, "", "--missing"), "");
        assert_eq!(
            custom_prop_lookup(&gs, &dom, nid, "::before", "--p"),
            "42px"
        );

        let all_raw = custom_props_all_json(&gs, &dom, nid, "");
        let all: serde_json::Value = serde_json::from_str(&all_raw).unwrap();
        assert_eq!(all["--a"], "10px");
        assert_eq!(all["--b"], "rgb(1, 2, 3)");
        assert_eq!(all["--c"], "10px");
        assert_eq!(all["--att"], "fixed");
    }

    #[test]
    fn cached_var_rules_reuses_arc_and_skips_custom_only_rules() {
        let dom = diting_dom::parse_html(
            r#"<!doctype html><html><head><style>
                :root { --t1: 1px; --t2: var(--t1); --t3: var(--t2); }
                #x { color: red; background-attachment: var(--att); --att: local; }
            </style></head><body><div id="x"></div></body></html>"#,
        );
        let nid = dom.query_selector("#x").unwrap().unwrap();
        let gs = JsState::new();

        let _ = computed_style_snapshot_json(&gs, &dom, nid, "");
        let first = cached_unmodeled_var_rules(&gs).expect("cache populated");
        let second = cached_unmodeled_var_rules(&gs).expect("cache hit");
        assert!(Arc::ptr_eq(&first, &second), "must reuse cached Arc");
        assert!(
            !first.iter().any(|(sel, _)| sel == ":root"),
            "custom-only :root rule must be filtered out"
        );
        assert!(
            first.iter().any(|(sel, decls)| sel == "#x"
                && decls.iter().any(|(p, _, _)| p == "background-attachment")),
            "unmodeled var() rule must be retained"
        );

        gs.release_layout_quiet();
        assert!(gs.var_rules_cache.borrow().is_none());
    }

    #[test]
    fn session_props_isolation_prevents_cross_session_tls_leak() {
        let dom_a =
            diting_dom::parse_html("<!doctype html><html><body><div id='a'></div></body></html>");
        let dom_b =
            diting_dom::parse_html("<!doctype html><html><body><div id='b'></div></body></html>");
        let nid_a = dom_a.query_selector("#a").unwrap().unwrap();
        let nid_b = dom_b.query_selector("#b").unwrap().unwrap();

        let gs_a = JsState::new();
        gs_a.registered_props.borrow_mut().push((
            "--only-a".to_string(),
            "<color>".to_string(),
            true,
            Some("rgb(10, 20, 30)".to_string()),
        ));
        let gs_b = JsState::new();
        gs_b.registered_props.borrow_mut().push((
            "--only-b".to_string(),
            "<length>".to_string(),
            false,
            Some("12px".to_string()),
        ));

        // Warm both sessions on the same thread, then query out of order.
        let _ = computed_style_snapshot_json(&gs_a, &dom_a, nid_a, "");
        let _ = computed_style_snapshot_json(&gs_b, &dom_b, nid_b, "");

        assert_eq!(
            custom_prop_lookup(&gs_a, &dom_a, nid_a, "", "--only-a"),
            "rgb(10, 20, 30)"
        );
        assert_eq!(custom_prop_lookup(&gs_a, &dom_a, nid_a, "", "--only-b"), "");
        assert_eq!(
            custom_prop_lookup(&gs_b, &dom_b, nid_b, "", "--only-b"),
            "12px"
        );
        assert_eq!(custom_prop_lookup(&gs_b, &dom_b, nid_b, "", "--only-a"), "");
    }

    #[test]
    fn get_computed_style_lazy_custom_props_and_bounded_cache_in_js() {
        let mut divs = String::new();
        for i in 0..90 {
            divs.push_str(&format!("<div id='d{i}'></div>"));
        }
        let html = format!(
            "<!doctype html><html><head><style>:root {{ --brand: rgb(7, 8, 9); --sz: 24px; }}</style></head><body>{divs}</body></html>"
        );
        let dom = diting_dom::parse_html(&html);
        let mut rt = JsRuntime::new();
        rt.set_dom(dom);
        rt.set_url("http://example.com/test");

        let val = rt
            .evaluate(
                r#"(() => {
                    const els = [];
                    for (let i = 0; i < 90; i++) {
                        const el = document.getElementById('d' + i);
                        els.push(el);
                        getComputedStyle(el).color;
                    }
                    const csLast = getComputedStyle(els[89]);
                    const brand = csLast.getPropertyValue('--brand');
                    const szBracket = csLast['--sz'];
                    const missing = csLast.getPropertyValue('--nope');
                    const lenBefore = csLast.length;
                    const names = Array.from(csLast);
                    const wm = globalThis.__diting_cs_st[0];
                    let retained = 0;
                    for (const el of els) {
                        if (wm.has(el)) retained++;
                    }
                    return {
                        brand,
                        szBracket,
                        missing,
                        hasBrandInList: names.includes('--brand'),
                        hasSzInList: names.includes('--sz'),
                        lenMatches: lenBefore === names.length,
                        retained,
                        oldestEvicted: !wm.has(els[0]),
                        newestKept: wm.has(els[89]),
                    };
                })()"#,
            )
            .unwrap();
        assert_eq!(val["brand"], "rgb(7, 8, 9)");
        assert_eq!(val["szBracket"], "24px");
        assert_eq!(val["missing"], "");
        assert_eq!(val["hasBrandInList"], true);
        assert_eq!(val["hasSzInList"], true);
        assert_eq!(val["lenMatches"], true);
        assert_eq!(val["retained"], 64);
        assert_eq!(val["oldestEvicted"], true);
        assert_eq!(val["newestKept"], true);
    }

    #[test]
    fn css_zoom_str_reads_zoom_accum_and_var_rules_skip_modeled_props() {
        let mut extra_rules = String::new();
        for i in 0..320 {
            extra_rules.push_str(&format!(".unused-{i} {{ color: var(--brand); }}\n"));
        }
        let html = format!(
            r#"<!doctype html><html><head><style>
                :root {{ --brand: rgb(11, 22, 33); --att: local; }}
                {extra_rules}
                #outer {{ zoom: 1.5; }}
                #inner {{ color: var(--brand); background-attachment: var(--att); }}
            </style></head><body>
                <div id="plain"></div>
                <div id="outer"><div id="inner"></div></div>
            </body></html>"#
        );
        let dom = diting_dom::parse_html(&html);
        let plain = dom.query_selector("#plain").unwrap().unwrap();
        let inner = dom.query_selector("#inner").unwrap().unwrap();
        let gs = JsState::new();

        assert_eq!(css_zoom_str(&gs, &dom, plain), "1");
        assert_eq!(css_zoom_str(&gs, &dom, inner), "1.5");

        let snap_raw = computed_style_snapshot_json(&gs, &dom, inner, "");
        let snap: serde_json::Value = serde_json::from_str(&snap_raw).unwrap();
        assert_eq!(snap["color"], "rgb(11, 22, 33)");
        assert_eq!(snap["background-attachment"], "local");
    }

    #[test]
    fn style_only_get_computed_style_skips_layout_solve_and_upgrades_on_layout_prop() {
        let html = r#"<!doctype html><html><head><style>
            #wrap { width: 400px; }
            #box {
                display: block;
                color: rgb(1, 2, 3);
                padding-top: 10%;
                width: 200px;
                height: 100px;
            }
        </style></head><body style="margin:0"><div id="wrap"><div id="box">hi</div></div></body></html>"#;
        let dom = diting_dom::parse_html(html);
        let mut rt = JsRuntime::new();
        rt.set_dom(dom);
        rt.set_url("http://example.com/test");

        let non_layout = rt
            .evaluate(
                r#"(() => {
                    const cs = getComputedStyle(document.getElementById('box'));
                    return [cs.display, cs.color, cs.visibility, cs.position];
                })()"#,
            )
            .unwrap();
        assert_eq!(
            non_layout,
            serde_json::json!(["block", "rgb(1, 2, 3)", "visible", "static"])
        );
        rt.with_state(|st| {
            assert_eq!(
                st.solves.get(),
                0,
                "non-layout getComputedStyle properties must not trigger Taffy layout solve"
            );
            assert!(st.layout_cache.borrow().is_none());
            assert!(st.style_cache.borrow().is_some());
        });

        // Requesting layout-dependent properties in the same epoch upgrades cleanly.
        let layout_props = rt
            .evaluate(
                r#"(() => {
                    const cs = getComputedStyle(document.getElementById('box'));
                    return [cs.paddingTop, cs.transformOrigin, cs.width];
                })()"#,
            )
            .unwrap();
        // content-box: border-box height is 100px + 40px padding-top = 140px -> transform-origin y = 70px.
        assert_eq!(
            layout_props,
            serde_json::json!(["40px", "100px 70px", "200px"])
        );
        rt.with_state(|st| {
            assert_eq!(st.solves.get(), 1);
            assert!(
                !st.layout_paint_ready.get(),
                "layout upgrade from getComputedStyle stays geometry-only (no PaintItems)"
            );
        });
    }

    #[test]
    fn style_only_get_computed_style_upgrades_for_container_query_descendant() {
        let html = r#"<!doctype html><html><head><style>
            #c { container-type: inline-size; width: 300px; }
            #plain { color: rgb(4, 5, 6); }
            @container (min-width: 200px) {
                #inside { color: rgb(9, 8, 7); }
            }
        </style></head><body><div id="plain"></div><div id="c"><div id="inside"></div></div></body></html>"#;
        let dom = diting_dom::parse_html(html);
        let mut rt = JsRuntime::new();
        rt.set_dom(dom);
        rt.set_url("http://example.com/test");

        let plain_color = rt
            .evaluate("getComputedStyle(document.getElementById('plain')).color")
            .unwrap();
        assert_eq!(plain_color, "rgb(4, 5, 6)");
        rt.with_state(|st| {
            assert_eq!(
                st.solves.get(),
                0,
                "element outside container-type ancestor stays style-only"
            );
        });

        let inside_color = rt
            .evaluate("getComputedStyle(document.getElementById('inside')).color")
            .unwrap();
        assert_eq!(inside_color, "rgb(9, 8, 7)");
    }
}
