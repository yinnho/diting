//! `IntersectionObserver` v2: visual effects & paint-order occlusion.

use crate::webidl::core::v8_util::{as_fn, as_obj, idx_obj, istr, prop_i32, prop_obj, prop_u32};
use crate::webidl::fetch::blob_form::{call_method, get_prop};
use v8::Local;

use super::intersection_geom::{
    color_is_visible, cs_px, cs_str, expand_for_filter_css, extract_shadow_lengths,
    flat_tree_parent, mat4_is_3d, rect_nums, split_top_level_commas,
};
use super::intersection_proj::{
    doc_of_node, enclosing_frame_el, mat4_transform_pt, parse_computed_transform_mat4,
    parse_transform_origin_xy, project_rect_mat4, untransformed_frame_vp_box,
};

fn gcs_for_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    pseudo: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Object>> {
    let gcs_k = istr(scope, b"getComputedStyle");
    v8::tc_scope!(let tc, scope);
    let raw_win = doc_of_node(tc, el)
        .and_then(|d| prop_obj(tc, d, "defaultView"))
        .map(|w| crate::webidl::iframe::iframe_context::unwrap_iframe_win(tc, w));
    if tc.has_caught() {
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
    let win = raw_win.unwrap_or_else(|| Local::new(tc, global));
    let mut gcs_fn = win.get(tc, gcs_k.into()).and_then(as_fn);
    if tc.has_caught() {
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
        gcs_fn = None;
    }
    let (gcs_fn, recv) = if let Some(f) = gcs_fn {
        (f, Local::<v8::Value>::from(win))
    } else {
        let f = global.get(tc, gcs_k.into()).and_then(as_fn)?;
        (f, Local::<v8::Value>::from(global))
    };
    let res = if let Some(p) = pseudo {
        gcs_fn.call(tc, recv, &[el.into(), p])
    } else {
        gcs_fn.call(tc, recv, &[el.into()])
    };
    if tc.has_caught() {
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
        return None;
    }
    res.and_then(as_obj)
}

fn elem_stacking_order(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> (i32, bool, bool) {
    let mut top_z = 0i32;
    let mut is_stacked = false;
    let mut has_preserve_3d_parent = false;
    let mut cur = Some(el);
    let mut depth = 0usize;
    while let Some(node) = cur {
        if depth > 64 {
            break;
        }
        if let Some(cs) = gcs_for_el(scope, global, node, None) {
            let pos = cs_str(scope, cs, "position");
            let zi_raw = cs_str(scope, cs, "z-index");
            let zi = zi_raw.parse::<i32>().ok();
            let op = cs_str(scope, cs, "opacity").parse::<f64>().unwrap_or(1.0);
            let tf = cs_str(scope, cs, "transform");
            let ts = cs_str(scope, cs, "transform-style");
            if depth > 0 && ts == "preserve-3d" {
                has_preserve_3d_parent = true;
            }
            let positioned = matches!(pos.as_str(), "relative" | "absolute" | "fixed" | "sticky");
            if let Some(z) = zi {
                if positioned || depth == 0 {
                    top_z = z;
                    is_stacked = true;
                }
            } else if positioned || op < 1.0 || (!tf.is_empty() && tf != "none") {
                is_stacked = true;
            }
        }
        cur = flat_tree_parent(scope, node);
        depth += 1;
    }
    (top_z, is_stacked, has_preserve_3d_parent)
}

fn has_zero_opacity_ancestor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let mut cur = flat_tree_parent(scope, el);
    for _ in 0..128 {
        let Some(anc) = cur else {
            break;
        };
        if let Some(cs) = gcs_for_el(scope, global, anc, None) {
            let op = cs_str(scope, cs, "opacity").parse::<f64>().unwrap_or(1.0);
            if op <= 0.0 {
                return true;
            }
        }
        cur = flat_tree_parent(scope, anc);
    }
    false
}

fn has_target_visual_effects(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    start_el: Local<'_, v8::Object>,
) -> bool {
    let mut cur_el = Some(start_el);
    for _ in 0..128 {
        let Some(el) = cur_el else {
            break;
        };
        if let Some(cs) = gcs_for_el(scope, global, el, None) {
            let op = cs_str(scope, cs, "opacity").parse::<f64>().unwrap_or(1.0);
            if op < 1.0 - 1e-6 {
                return true;
            }
            for prop in [
                "filter",
                "backdrop-filter",
                "clip-path",
                "mask-image",
                "-webkit-mask-image",
                "perspective",
                "-webkit-box-reflect",
            ] {
                let v = cs_str(scope, cs, prop);
                if !v.is_empty() && v != "none" {
                    return true;
                }
            }
            let mbm = cs_str(scope, cs, "mix-blend-mode");
            if !mbm.is_empty() && mbm != "normal" {
                return true;
            }
            let tf = cs_str(scope, cs, "transform");
            if !tf.is_empty()
                && tf != "none"
                && let Some(m) = parse_computed_transform_mat4(&tf)
            {
                // W3C IOv2: 3D transforms and 2D non-axis-aligned transforms
                // (skew / rotation, where off-diagonal linear terms are non-zero)
                // mark the target as having distorting visual effects.
                if mat4_is_3d(&m) || m[1].abs() > 1e-5 || m[4].abs() > 1e-5 {
                    return true;
                }
            }
        }
        if let Some(p) = flat_tree_parent(scope, el) {
            cur_el = Some(p);
        } else if let Some(doc) = doc_of_node(scope, el) {
            cur_el = enclosing_frame_el(scope, doc);
        } else {
            break;
        }
    }
    false
}

fn scan_first_line_rules(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> (String, String, String, f64, f64) {
    let mut bg = String::new();
    let mut bgi = String::new();
    let mut bsh = String::new();
    let mut fs = 0.0f64;
    let mut lh = 0.0f64;
    let Some(sheets) = prop_obj(scope, doc, "styleSheets") else {
        return (bg, bgi, bsh, fs, lh);
    };
    let slen = prop_u32(scope, sheets, "length").unwrap_or(0).min(32);
    let k_bgc = istr(scope, b"background-color");
    let k_bg = istr(scope, b"background");
    let k_bgi = istr(scope, b"background-image");
    let k_bsh = istr(scope, b"box-shadow");
    let k_fs = istr(scope, b"font-size");
    let k_lh = istr(scope, b"line-height");
    let parse_px = |s: &str| -> Option<f64> {
        s.trim()
            .strip_suffix("px")
            .and_then(|n| n.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
    };
    for si in 0..slen {
        let Some(sh) = idx_obj(scope, sheets, si) else {
            continue;
        };
        let Some(rules) = prop_obj(scope, sh, "cssRules") else {
            continue;
        };
        let rlen = prop_u32(scope, rules, "length").unwrap_or(0).min(256);
        for ri in 0..rlen {
            let Some(rule) = idx_obj(scope, rules, ri) else {
                continue;
            };
            let Some(sel_s) = get_prop(scope, rule, "selectorText")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
            else {
                continue;
            };
            let matched = sel_s.split(',').any(|part| {
                let t = part.trim();
                let low = t.to_ascii_lowercase();
                let base_opt = low
                    .strip_suffix("::first-line")
                    .or_else(|| low.strip_suffix(":first-line"))
                    .and_then(|rest| t.get(..rest.len()))
                    .map(str::trim);
                let Some(base) = base_opt else {
                    return false;
                };
                if base.is_empty() {
                    return true;
                }
                v8::tc_scope!(let tc, scope);
                let Some(bv) = v8::String::new(tc, base) else {
                    return false;
                };
                call_method(tc, el, "matches", &[bv.into()]).is_some_and(|v| v.boolean_value(tc))
            });
            if !matched {
                continue;
            }
            let Some(rst) = prop_obj(scope, rule, "style") else {
                continue;
            };
            let read = |scope: &mut v8::PinScope<'_, '_>, key: Local<'_, v8::String>| -> String {
                call_method(scope, rst, "getPropertyValue", &[key.into()])
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope).trim().to_string())
                    .unwrap_or_default()
            };
            let v_bgc = read(scope, k_bgc);
            if !v_bgc.is_empty() {
                bg = v_bgc;
            } else {
                let v_bg = read(scope, k_bg);
                if !v_bg.is_empty() {
                    bg = v_bg;
                }
            }
            let v_bgi = read(scope, k_bgi);
            if !v_bgi.is_empty() {
                bgi = v_bgi;
            }
            let v_bsh = read(scope, k_bsh);
            if !v_bsh.is_empty() {
                bsh = v_bsh;
            }
            if let Some(n) = parse_px(&read(scope, k_fs)) {
                fs = n;
            }
            if let Some(n) = parse_px(&read(scope, k_lh)) {
                lh = n;
            }
        }
    }
    (bg, bgi, bsh, fs, lh)
}

#[allow(clippy::too_many_arguments)] // First-line paint rect probe takes V8 scope, target rect, and intersection state
fn push_first_line_paint_rects(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    cs: Local<'_, v8::Object>,
    base_r: (f64, f64, f64, f64),
    paint_rects: &mut Vec<(f64, f64, f64, f64)>,
) {
    let fl_s = istr(scope, b"::first-line");
    let fl_cs = gcs_for_el(scope, global, el, Some(fl_s.into()));
    let mut fl_bg = fl_cs
        .map(|c| cs_str(scope, c, "background-color"))
        .unwrap_or_default();
    let mut fl_bgi = fl_cs
        .map(|c| cs_str(scope, c, "background-image"))
        .unwrap_or_default();
    let mut fl_bsh = fl_cs
        .map(|c| cs_str(scope, c, "box-shadow"))
        .unwrap_or_default();
    let mut lh_raw = fl_cs.map(|c| cs_px(scope, c, "line-height")).unwrap_or(0.0);
    let mut fl_fs = fl_cs.map(|c| cs_px(scope, c, "font-size")).unwrap_or(0.0);
    let (r_bg, r_bgi, r_bsh, r_fs, r_lh) = scan_first_line_rules(scope, doc, el);
    if !r_bg.is_empty() {
        fl_bg = r_bg;
    }
    if !r_bgi.is_empty() {
        fl_bgi = r_bgi;
    }
    if !r_bsh.is_empty() {
        fl_bsh = r_bsh;
    }
    if r_fs > 0.0 {
        fl_fs = r_fs;
    }
    if r_lh > 0.0 {
        lh_raw = r_lh;
    }
    let has_fl_bg = color_is_visible(&fl_bg) || (!fl_bgi.is_empty() && fl_bgi != "none");
    let has_fl_shadow = !fl_bsh.is_empty() && fl_bsh != "none";
    if !has_fl_bg && !has_fl_shadow {
        return;
    }
    let ox = cs_str(scope, cs, "overflow-x");
    let oy = cs_str(scope, cs, "overflow-y");
    let clips_x = !ox.is_empty() && ox != "visible";
    let clips_y = !oy.is_empty() && oy != "visible";
    let clip_rect = |(x0, y0, x1, y1): (f64, f64, f64, f64)| -> Option<(f64, f64, f64, f64)> {
        let cx0 = if clips_x { x0.max(base_r.0) } else { x0 };
        let cy0 = if clips_y { y0.max(base_r.1) } else { y0 };
        let cx1 = if clips_x { x1.min(base_r.2) } else { x1 };
        let cy1 = if clips_y { y1.min(base_r.3) } else { y1 };
        (cx1 > cx0 && cy1 > cy0).then_some((cx0, cy0, cx1, cy1))
    };
    let el_lh = cs_px(scope, cs, "line-height");
    let fs = fl_fs.max(cs_px(scope, cs, "font-size"));
    let lh = if lh_raw > 0.0 {
        lh_raw
    } else if el_lh > 0.0 {
        el_lh
    } else if fs > 0.0 {
        fs * 1.2
    } else {
        (base_r.3 - base_r.1).max(0.0)
    };
    let ink_h = if fs > 0.0 { fs } else { lh };
    let ink_y0 = base_r.1 + (lh - ink_h) * 0.5;
    let ink_box = (base_r.0, ink_y0, base_r.2, ink_y0 + ink_h);
    if has_fl_bg && let Some(r) = clip_rect(ink_box) {
        paint_rects.push(r);
    }
    if has_fl_shadow {
        for part in split_top_level_commas(&fl_bsh) {
            let (is_inset, nums) = extract_shadow_lengths(part);
            if !is_inset && nums.len() >= 2 {
                let ox = nums[0];
                let oy = nums[1];
                let blur = nums.get(2).copied().unwrap_or(0.0).abs() * 1.5;
                let spread = nums.get(3).copied().unwrap_or(0.0);
                let sr = (
                    ink_box.0 + ox - spread - blur,
                    ink_box.1 + oy - spread - blur,
                    ink_box.2 + ox + spread + blur,
                    ink_box.3 + oy + spread + blur,
                );
                if let Some(r) = clip_rect(sr) {
                    paint_rects.push(r);
                }
            }
        }
    }
}

fn is_occluded_in_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    subject: Local<'_, v8::Object>,
    (tx0, ty0, tx1, ty1): (f64, f64, f64, f64),
) -> bool {
    if tx1 <= tx0 || ty1 <= ty0 {
        return false;
    }
    let (subj_z, subj_stacked, subj_p3d) = elem_stacking_order(scope, global, subject);
    let sel = istr(scope, b"*");
    let Some(all) = call_method(scope, doc, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        return false;
    };
    let batch_rects: Option<std::collections::HashMap<i32, [f64; 4]>> = {
        let top_doc = prop_obj(scope, global, "document");
        let is_top = top_doc.is_some_and(|td| doc.strict_equals(td.into()));
        let (doc_root_nid, iframe_vp) = if is_top {
            (None, None)
        } else {
            let de = prop_obj(scope, doc, "documentElement");
            let rnid = de.and_then(|d| super::domcore_node::nid_i32(scope, d));
            let ivp = de
                .and_then(|d| super::domcore_elem_box::resolve_iframe_vp_cached(scope, global, d));
            (rnid, ivp)
        };
        if is_top || (doc_root_nid.is_some() && iframe_vp.is_some()) {
            crate::layout_host::with_layout_host_ref(scope, |h| {
                h.io_v2_doc_rects(doc_root_nid, iframe_vp)
            })
            .flatten()
            .map(|vec| vec.into_iter().collect())
        } else {
            None
        }
    };
    let len = prop_u32(scope, all, "length").unwrap_or(0).min(2048);
    let mut seen_subject = false;
    for i in 0..len {
        let Some(el) = idx_obj(scope, all, i) else {
            continue;
        };
        if el.strict_equals(subject.into()) {
            seen_subject = true;
            continue;
        }
        let tag = get_prop(scope, el, "localName")
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        if matches!(
            tag.as_str(),
            "html"
                | "head"
                | "body"
                | "style"
                | "script"
                | "meta"
                | "link"
                | "title"
                | "defs"
                | "filter"
                | "clippath"
                | "mask"
                | "fegaussianblur"
                | "feoffset"
                | "fedropshadow"
                | "fecolormatrix"
                | "femerge"
                | "femergenode"
                | "fecomposite"
                | "feblend"
        ) {
            continue;
        }
        if call_method(scope, el, "contains", &[subject.into()])
            .is_some_and(|v| v.boolean_value(scope))
            || call_method(scope, subject, "contains", &[el.into()])
                .is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        let Some(cs) = gcs_for_el(scope, global, el, None) else {
            continue;
        };
        if cs_str(scope, cs, "display") == "none" {
            continue;
        }
        let vis = cs_str(scope, cs, "visibility");
        if !vis.is_empty() && vis != "visible" {
            continue;
        }
        let op = cs_str(scope, cs, "opacity").parse::<f64>().unwrap_or(1.0);
        if op <= 0.0 || has_zero_opacity_ancestor(scope, global, el) {
            continue;
        }
        let (el_z, el_stacked, el_p3d) = elem_stacking_order(scope, global, el);
        let (mut ex, mut ey, mut ew, mut eh) = if let Some(ref map) = batch_rects
            && let Some(nid) = super::domcore_node::nid_i32(scope, el)
            && let Some(&r) = map.get(&nid)
        {
            (r[0], r[1], r[2], r[3])
        } else {
            let Some(rect_o) =
                call_method(scope, el, "getBoundingClientRect", &[]).and_then(as_obj)
            else {
                continue;
            };
            rect_nums(scope, rect_o)
        };
        if ew == 0.0
            && eh == 0.0
            && let Some((sx, sy, sw, sh)) =
                super::intersection_api::svg_elem_vp_rect(scope, el, &tag)
        {
            ex = sx;
            ey = sy;
            ew = sw;
            eh = sh;
        }
        let base_r = (ex, ey, ex + ew, ey + eh);
        let refl_css = super::intersection_api::matched_box_reflect(scope, doc, el, cs);
        if let Some((px0, py0, px1, py1)) =
            super::intersection_api::box_reflect_rect(&refl_css, base_r)
            && px0 < tx1
            && px1 > tx0
            && py0 < ty1
            && py1 > ty0
        {
            return true;
        }
        let mut paints_after = if el_z != subj_z {
            el_z > subj_z
        } else if el_stacked != subj_stacked {
            el_stacked
        } else {
            seen_subject
        };
        // 3D preserve-3d depth test against z=0 plane of subject.
        let tf = cs_str(scope, cs, "transform");
        if (el_p3d || subj_p3d)
            && !tf.is_empty()
            && tf != "none"
            && let Some(m) = parse_computed_transform_mat4(&tf)
            && mat4_is_3d(&m)
        {
            let (ox, oy) =
                parse_transform_origin_xy(&cs_str(scope, cs, "transform-origin"), ew, eh);
            let mut max_z = f64::NEG_INFINITY;
            for &(cx, cy) in &[(0.0, 0.0), (ew, 0.0), (0.0, eh), (ew, eh)] {
                let pt = mat4_transform_pt(&m, cx - ox, cy - oy);
                let z = if pt[3].abs() > 1e-6 {
                    pt[2] / pt[3]
                } else {
                    pt[2]
                };
                if z > max_z {
                    max_z = z;
                }
            }
            if max_z > 0.01 {
                paints_after = true;
            } else if max_z < -0.01 {
                paints_after = false;
            }
        }
        if !paints_after {
            continue;
        }
        let mut paint_rects: Vec<(f64, f64, f64, f64)> = Vec::new();
        let bg = cs_str(scope, cs, "background-color");
        let bgi = cs_str(scope, cs, "background-image");
        let has_border = ["top", "right", "bottom", "left"].iter().any(|side| {
            cs_px(scope, cs, &format!("border-{side}-width")) > 0.0
                && cs_str(scope, cs, &format!("border-{side}-style")) != "none"
                && color_is_visible(&cs_str(scope, cs, &format!("border-{side}-color")))
        });
        let is_replaced = matches!(
            tag.as_str(),
            "img"
                | "canvas"
                | "video"
                | "iframe"
                | "input"
                | "textarea"
                | "select"
                | "button"
                | "rect"
                | "circle"
                | "ellipse"
                | "path"
                | "polygon"
                | "foreignobject"
        );
        let has_visible_text = if color_is_visible(&cs_str(scope, cs, "color")) {
            prop_obj(scope, el, "childNodes").is_some_and(|cn| {
                let cl = prop_u32(scope, cn, "length").unwrap_or(0);
                for j in 0..cl.min(16) {
                    if let Some(ch) = idx_obj(scope, cn, j)
                        && prop_i32(scope, ch, "nodeType") == Some(3)
                        && get_prop(scope, ch, "data")
                            .is_some_and(|d| !d.to_rust_string_lossy(scope).trim().is_empty())
                    {
                        return true;
                    }
                }
                false
            })
        } else {
            false
        };
        let base_paints = color_is_visible(&bg)
            || (!bgi.is_empty() && bgi != "none")
            || has_border
            || is_replaced
            || has_visible_text;
        let filter_s = cs_str(scope, cs, "filter");
        if let Some(fr) = expand_for_filter_css(scope, doc, &filter_s, base_r) {
            paint_rects.push(fr);
        } else if base_paints && ew > 0.0 && eh > 0.0 {
            paint_rects.push(base_r);
        }
        let bsh = cs_str(scope, cs, "box-shadow");
        if !bsh.is_empty() && bsh != "none" {
            let mut frag_rects: Vec<(f64, f64, f64, f64)> = Vec::new();
            if let Some(crs) = call_method(scope, el, "getClientRects", &[]).and_then(as_obj) {
                let cr_len = prop_u32(scope, crs, "length").unwrap_or(0).min(64);
                for ci in 0..cr_len {
                    if let Some(cr) = idx_obj(scope, crs, ci) {
                        let (cx, cy, cw, ch) = rect_nums(scope, cr);
                        if cw > 0.0 && ch > 0.0 {
                            frag_rects.push((cx, cy, cx + cw, cy + ch));
                        }
                    }
                }
            }
            if frag_rects.is_empty() {
                frag_rects.push(base_r);
            }
            for part in split_top_level_commas(&bsh) {
                let (is_inset, nums) = extract_shadow_lengths(part);
                if !is_inset && nums.len() >= 2 {
                    let ox = nums[0];
                    let oy = nums[1];
                    let blur = nums.get(2).copied().unwrap_or(0.0).abs() * 1.5;
                    let spread = nums.get(3).copied().unwrap_or(0.0);
                    for &(fx0, fy0, fx1, fy1) in &frag_rects {
                        let sx0 = fx0 + ox - spread - blur;
                        let sy0 = fy0 + oy - spread - blur;
                        let sx1 = fx1 + ox + spread + blur;
                        let sy1 = fy1 + oy + spread + blur;
                        if sx1 > sx0 && sy1 > sy0 {
                            paint_rects.push((sx0, sy0, sx1, sy1));
                        }
                    }
                }
            }
        }
        let tsh = cs_str(scope, cs, "text-shadow");
        if !tsh.is_empty() && tsh != "none" {
            for part in split_top_level_commas(&tsh) {
                let (_, nums) = extract_shadow_lengths(part);
                if nums.len() >= 2 {
                    let ox = nums[0];
                    let oy = nums[1];
                    let blur = nums.get(2).copied().unwrap_or(0.0).abs() * 1.5;
                    let sx0 = base_r.0 + ox - blur;
                    let sy0 = base_r.1 + oy - blur;
                    let sx1 = base_r.2 + ox + blur;
                    let sy1 = base_r.3 + oy + blur;
                    if sx1 > sx0 && sy1 > sy0 {
                        paint_rects.push((sx0, sy0, sx1, sy1));
                    }
                }
            }
        }
        if ew > 0.0 {
            push_first_line_paint_rects(scope, global, doc, el, cs, base_r, &mut paint_rects);
        }
        for (px0, py0, px1, py1) in paint_rects {
            if px0 < tx1 && px1 > tx0 && py0 < ty1 && py1 > ty0 {
                return true;
            }
        }
    }
    false
}

pub(crate) fn evaluate_target_visibility(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ix0: f64,
    iy0: f64,
    iw: f64,
    ih: f64,
) -> bool {
    if has_target_visual_effects(scope, global, target) {
        return false;
    }
    let Some(mut cur_doc) = doc_of_node(scope, target) else {
        return true;
    };
    let mut cur_subj = target;
    let mut rx0 = ix0;
    let mut ry0 = iy0;
    let mut rx1 = ix0 + iw;
    let mut ry1 = iy0 + ih;
    for _ in 0..8 {
        if is_occluded_in_doc(scope, global, cur_doc, cur_subj, (rx0, ry0, rx1, ry1)) {
            return false;
        }
        let Some(frame_el) = enclosing_frame_el(scope, cur_doc) else {
            break;
        };
        let (fx, fy, fw, fh) = untransformed_frame_vp_box(scope, global, frame_el);
        let (cb_l, cb_t, tf_str, to_str) = gcs_for_el(scope, global, frame_el, None)
            .map(|cs| {
                (
                    cs_px(scope, cs, "borderLeftWidth") + cs_px(scope, cs, "paddingLeft"),
                    cs_px(scope, cs, "borderTopWidth") + cs_px(scope, cs, "paddingTop"),
                    cs_str(scope, cs, "transform"),
                    cs_str(scope, cs, "transformOrigin"),
                )
            })
            .unwrap_or((0.0, 0.0, String::new(), String::new()));
        let local_r = (rx0 + cb_l, ry0 + cb_t, rx1 + cb_l, ry1 + cb_t);
        if let Some(m) = parse_computed_transform_mat4(&tf_str) {
            let origin = parse_transform_origin_xy(&to_str, fw, fh);
            if let Some(proj) = project_rect_mat4(local_r, origin, (fx, fy), &m) {
                rx0 = proj.0;
                ry0 = proj.1;
                rx1 = proj.2;
                ry1 = proj.3;
            }
        } else if let Some(frect) =
            call_method(scope, frame_el, "getBoundingClientRect", &[]).and_then(as_obj)
        {
            let (bfx, bfy, bfw, bfh) = rect_nums(scope, frect);
            rx0 = (bfx + local_r.0).max(bfx);
            ry0 = (bfy + local_r.1).max(bfy);
            rx1 = (bfx + local_r.2).min(bfx + bfw);
            ry1 = (bfy + local_r.3).min(bfy + bfh);
        }
        cur_subj = frame_el;
        let Some(parent_doc) = doc_of_node(scope, frame_el) else {
            break;
        };
        cur_doc = parent_doc;
    }
    true
}
