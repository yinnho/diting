//! CSS.registerProperty and Element/Range client rects.
//!
//! Replaces:
//! - `css_register.js`
//! - `client_rects.js`

use crate::webidl::core::v8_util::{priv_call, priv_get_fn, priv_get_map, priv_set};
use v8::{self, Local};

use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{make_native_fn, RawCb};
use crate::webidl::window::tail_dom_canvas::proto_of;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_custom_prop_initial, cb_css_register_property, cb_el_get_client_rects,
    cb_range_get_client_rects, cb_range_get_bounding_client_rect,
);

use crate::webidl::core::v8_util::{
    as_fn, as_obj, mark_native_val as mark_native, prop_bool, prop_f64, prop_i32, prop_obj,
    prop_to_str, prop_u32, webidl_cb,
};

// ============================================================================
// 1. css_register.js (backed by single-stack `diting_css::props_syntax`)
// ============================================================================

webidl_cb!(fn cb_custom_prop_initial(scope, global, args, mut rv) {
    if let Some(map) = priv_get_map(scope, global, b"diting:css_reg_map") {
        if let Some(entry_v) = map.get(scope, args.get(0)) {
            if let Some(entry) = as_obj(entry_v) {
                if let Some(init) = get_prop(scope, entry, "initial") {
                    rv.set(init);
                    return;
                }
            }
        }
    }
    rv.set_undefined();
});

webidl_cb!(fn cb_css_register_property(scope, global, args) -> Option<()> {
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'registerProperty' on 'CSS': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let def_v = args.get(0);
    if def_v.is_null() || (!def_v.is_object() && !def_v.is_function()) {
        throw_type_error(
            scope,
            "Failed to execute 'registerProperty' on 'CSS': The provided value is not of type 'PropertyDefinition'.",
        );
        return None;
    }
    let def = as_obj(def_v)?;
    // CSS Properties & Values 1 (2025): `inherits` is optional and defaults to `true`.
    let inherits_v = get_prop(scope, def, "inherits")?;
    let inherits = if inherits_v.is_undefined() {
        true
    } else {
        inherits_v.boolean_value(scope)
    };
    let name_v = get_prop(scope, def, "name")?;
    if name_v.is_undefined() {
        throw_type_error(
            scope,
            "Failed to execute 'registerProperty' on 'CSS': Failed to read the 'name' property from 'PropertyDefinition': Required member is undefined.",
        );
        return None;
    }
    let name_s = name_v.to_string(scope)?;
    let name = name_s.to_rust_string_lossy(scope);

    let syntax_v = get_prop(scope, def, "syntax")?;
    let syntax = if syntax_v.is_undefined() {
        "*".to_string()
    } else {
        let ss = syntax_v.to_string(scope)?;
        ss.to_rust_string_lossy(scope)
    };

    if !diting_css::props_syntax::is_valid_js_custom_property_name(&name) {
        throw_dom_exception(
            scope,
            "Failed to execute 'registerProperty' on 'CSS': Custom property names must start with '--'.",
            "SyntaxError",
        );
        return None;
    }

    let map = priv_get_map(scope, global, b"diting:css_reg_map")?;
    let name_js = v8_str(scope, &name);
    if map.has(scope, name_js.into()) == Some(true) {
        throw_dom_exception(
            scope,
            "Failed to execute 'registerProperty' on 'CSS': The name provided has already been registered.",
            "InvalidModificationError",
        );
        return None;
    }

    if diting_css::props_syntax::parse_syntax(&syntax).is_none() {
        throw_dom_exception(
            scope,
            "Failed to execute 'registerProperty' on 'CSS': The syntax provided is not a valid custom property syntax.",
            "SyntaxError",
        );
        return None;
    }

    // CSS Properties & Values 1 (2025): `initialValue` is optional for ANY syntax;
    // when omitted, the initial value is guaranteed-invalid.
    let init_v = get_prop(scope, def, "initialValue")?;
    let initial = if init_v.is_undefined() {
        String::new()
    } else {
        let is = init_v.to_string(scope)?;
        let iv = is.to_rust_string_lossy(scope);
        if let Err(reason) = diting_css::props_syntax::validate_initial_value(&syntax, &iv) {
            let msg = format!("Failed to execute 'registerProperty' on 'CSS': {reason}");
            throw_dom_exception(scope, &msg, "SyntaxError");
            return None;
        }
        iv.trim().to_string()
    };

    let entry = v8::Object::new(scope);
    let syn_js = v8_str(scope, &syntax);
    let inh_js = v8::Boolean::new(scope, inherits);
    let ini_js = v8_str(scope, &initial);
    set_prop(scope, entry, "syntax", syn_js.into());
    set_prop(scope, entry, "inherits", inh_js.into());
    set_prop(scope, entry, "initial", ini_js.into());
    let _ = map.set(scope, name_js.into(), entry.into());

    if let Some(ops_v) = get_prop(scope, global, "_OPS") {
        if let Some(ops) = as_obj(ops_v) {
            let _ = call_method(
                scope,
                ops,
                "op_register_property",
                &[name_js.into(), syn_js.into(), inh_js.into(), ini_js.into()],
            );
        }
    }
    let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
        st.has_waapi_or_reg_props.set(true);
    });
    crate::webidl::core::bootstrap::bump_mutation_epoch(scope, global);
});

pub fn install_css_register(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let reg = v8::Map::new(scope);
    priv_set(scope, global, b"diting:css_reg_map", reg.into());

    if let Some(f) = make_native_fn(
        scope,
        cb_custom_prop_initial,
        "__customPropInitial",
        1,
        None,
    ) {
        set_prop(scope, global, "__customPropInitial", f.into());
    }
    if let Some(css_v) = get_prop(scope, global, "CSS") {
        if let Some(css_obj) = as_obj(css_v) {
            if let Some(f) =
                make_native_fn(scope, cb_css_register_property, "registerProperty", 1, None)
            {
                set_prop(scope, css_obj, "registerProperty", f.into());
                mark_native(scope, global, f.into());
            }
        }
    }
}

// ============================================================================
// 2. client_rects.js
// ============================================================================

pub(crate) fn get_scroll_xy(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> (f64, f64) {
    let nid = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "documentElement"))
        .and_then(as_obj)
        .and_then(|r| crate::dom_wrapper::dom_node_nid_opt(scope, r))
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    crate::layout_host::with_layout_host_ref(scope, |h| h.scroll_pos(nid, true))
        .unwrap_or((0.0, 0.0))
}

fn make_rect<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> Local<'s, v8::Value> {
    if let Some(dc_v) = get_prop(scope, global, "DOMRect") {
        if let Some(dc) = as_fn(dc_v) {
            let xv = v8::Number::new(scope, x);
            let yv = v8::Number::new(scope, y);
            let wv = v8::Number::new(scope, w);
            let hv = v8::Number::new(scope, h);
            if let Some(r) = dc.new_instance(scope, &[xv.into(), yv.into(), wv.into(), hv.into()]) {
                return r.into();
            }
        }
    }
    let o = v8::Object::new(scope);
    let xv = v8::Number::new(scope, x);
    let yv = v8::Number::new(scope, y);
    let wv = v8::Number::new(scope, w);
    let hv = v8::Number::new(scope, h);
    let rv = v8::Number::new(scope, x + w);
    let bv = v8::Number::new(scope, y + h);
    set_prop(scope, o, "x", xv.into());
    set_prop(scope, o, "y", yv.into());
    set_prop(scope, o, "width", wv.into());
    set_prop(scope, o, "height", hv.into());
    set_prop(scope, o, "top", yv.into());
    set_prop(scope, o, "left", xv.into());
    set_prop(scope, o, "right", rv.into());
    set_prop(scope, o, "bottom", bv.into());
    o.into()
}

pub(crate) fn ask_rects(
    scope: &mut v8::PinScope<'_, '_>,
    is_text: bool,
    nid: i32,
    from: u32,
    to: u32,
) -> Option<Vec<[f64; 4]>> {
    crate::layout_host::with_layout_host_ref(scope, |h| h.text_elem_rects(is_text, nid, from, to))
        .flatten()
}

fn to_client_rects<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rects: &[[f64; 4]],
    skip_scroll: bool,
) -> Vec<Local<'s, v8::Value>> {
    let (sx, sy) = if skip_scroll {
        (0.0, 0.0)
    } else {
        get_scroll_xy(scope, global)
    };
    rects
        .iter()
        .map(|r| {
            let (x, y, w, h) = crate::webidl::cssom::font_presence::clean_rect4(*r);
            make_rect(scope, global, x - sx, y - sy, w, h)
        })
        .collect()
}

fn make_rect_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    items: &[Local<'s, v8::Value>],
) -> Local<'s, v8::Value> {
    let arr = v8::Array::new_with_elements(scope, items);
    priv_call(scope, global, b"diting#g:mkRectList", &[arr.into()]).unwrap_or_else(|| arr.into())
}

fn make_rect_list_from_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    priv_call(scope, global, b"diting#g:mkRectList", &[val]).unwrap_or(val)
}

fn parse_css_px_opt(s: &str) -> Option<f64> {
    s.trim()
        .strip_suffix("px")
        .and_then(|n| n.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
}

fn try_multicol_client_rects<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    base_rect: [f64; 4],
) -> Option<Vec<Local<'s, v8::Value>>> {
    let [ex, ey, ew, eh] = base_rect;
    if ew <= 0.0 || eh <= 0.0 {
        return None;
    }
    let mut cur = prop_obj(scope, el, "parentElement");
    let mut mc: Option<(Local<v8::Object>, usize, f64, bool)> = None;
    for _ in 0..32 {
        let Some(p) = cur else {
            break;
        };
        if let Some(cs) =
            call_global(scope, global, "getComputedStyle", &[p.into()]).and_then(as_obj)
        {
            let cc_s = prop_to_str(scope, cs, "columnCount").unwrap_or_default();
            if let Ok(cols) = cc_s.trim().parse::<usize>() {
                if cols >= 2 {
                    let gap =
                        parse_css_px_opt(&prop_to_str(scope, cs, "columnGap").unwrap_or_default())
                            .unwrap_or(16.0)
                            .max(0.0);
                    let wm = prop_to_str(scope, cs, "writingMode").unwrap_or_default();
                    let vertical = wm.starts_with("vertical") || wm.starts_with("sideways");
                    mc = Some((p, cols.min(64), gap, vertical));
                    break;
                }
            }
        }
        cur = prop_obj(scope, p, "parentElement");
    }
    let (mc_el, cols, gap, vertical) = mc?;
    let mc_cs = call_global(scope, global, "getComputedStyle", &[mc_el.into()]).and_then(as_obj)?;
    let mc_bcr = call_method(scope, mc_el, "getBoundingClientRect", &[]).and_then(as_obj)?;
    let bl = parse_css_px_opt(&prop_to_str(scope, mc_cs, "borderLeftWidth").unwrap_or_default())
        .unwrap_or(0.0);
    let br = parse_css_px_opt(&prop_to_str(scope, mc_cs, "borderRightWidth").unwrap_or_default())
        .unwrap_or(0.0);
    let bt = parse_css_px_opt(&prop_to_str(scope, mc_cs, "borderTopWidth").unwrap_or_default())
        .unwrap_or(0.0);
    let bb = parse_css_px_opt(&prop_to_str(scope, mc_cs, "borderBottomWidth").unwrap_or_default())
        .unwrap_or(0.0);
    let pl = parse_css_px_opt(&prop_to_str(scope, mc_cs, "paddingLeft").unwrap_or_default())
        .unwrap_or(0.0);
    let pr = parse_css_px_opt(&prop_to_str(scope, mc_cs, "paddingRight").unwrap_or_default())
        .unwrap_or(0.0);
    let pt = parse_css_px_opt(&prop_to_str(scope, mc_cs, "paddingTop").unwrap_or_default())
        .unwrap_or(0.0);
    let pb = parse_css_px_opt(&prop_to_str(scope, mc_cs, "paddingBottom").unwrap_or_default())
        .unwrap_or(0.0);
    let mc_x = prop_f64(scope, mc_bcr, "left").unwrap_or(0.0) + bl + pl;
    let mc_y = prop_f64(scope, mc_bcr, "top").unwrap_or(0.0) + bt + pt;
    let mc_cw = (prop_f64(scope, mc_bcr, "width").unwrap_or(0.0) - bl - br - pl - pr).max(0.0);
    let mc_ch = (prop_f64(scope, mc_bcr, "height").unwrap_or(0.0) - bt - bb - pt - pb).max(0.0);
    if mc_cw <= 0.0 || mc_ch <= 0.0 {
        return None;
    }
    let mut out = Vec::new();
    if !vertical {
        let col_w = ((mc_cw - gap * ((cols - 1) as f64)) / (cols as f64)).max(0.0);
        let col_step = col_w + gap;
        let col_h = mc_ch;
        let start = ey - mc_y;
        let end = start + eh;
        if end <= col_h + 0.5 && start >= -0.5 && ew <= col_w + 0.5 {
            return None;
        }
        let frag_w = ew.min(col_w);
        for k in 0..cols {
            let s0 = (k as f64) * col_h;
            let s1 = if k + 1 == cols {
                end.max(s0 + col_h)
            } else {
                ((k + 1) as f64) * col_h
            };
            let lo = start.max(s0);
            let hi = end.min(s1);
            if hi > lo + 0.01 {
                let fx = mc_x
                    + (k as f64) * col_step
                    + (ex - mc_x).clamp(0.0, (col_w - frag_w).max(0.0));
                let fy = mc_y + (lo - s0);
                out.push(make_rect(scope, global, fx, fy, frag_w, hi - lo));
            }
        }
    } else {
        // Vertical writing mode: columns stack vertically along the container's height.
        let col_h = ((mc_ch - gap * ((cols - 1) as f64)) / (cols as f64)).max(0.0);
        let col_step = col_h + gap;
        let start = ey - mc_y;
        let end = start + eh;
        if end <= col_h + 0.5 || start >= col_h - 0.5 {
            return None;
        }
        for k in 0..cols {
            let s0 = (k as f64) * col_step;
            let s1 = s0 + col_h;
            let lo = start.max(s0);
            let hi = end.min(s1);
            if hi > lo + 0.01 {
                out.push(make_rect(scope, global, ex, mc_y + lo, ew, hi - lo));
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

webidl_cb!(fn cb_el_get_client_rects(scope, global, args, mut rv) {
    let this = args.this();
    if !crate::dom_wrapper::dom_node_nid_and_brand(scope, this)
        .is_some_and(|(_, b)| (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0)
    {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    }
    let orig_fn = priv_get_fn(scope, global, b"diting#s:orig_get_client_rects");

    if prop_bool(scope, this, "isConnected") {
        let mut cur = Some(this);
        let mut steps = 0usize;
        while let Some(p) = cur {
            if steps >= 16_384 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
                break;
            }
            steps += 1;
            let nt = prop_i32(scope, p, "nodeType").unwrap_or(0);
            if nt != 1 {
                break;
            }
            if let Some(cs_v) = call_global(scope, global, "getComputedStyle", &[p.into()]) {
                if let Some(cs) = as_obj(cs_v) {
                    let disp = prop_to_str(scope, cs, "display").unwrap_or_default();
                    if disp == "none" || (steps == 1 && disp == "contents") {
                        rv.set(make_rect_list(scope, global, &[]));
                        return;
                    }
                }
            }
            cur = prop_obj(scope, p, "parentElement").filter(|next| !next.strict_equals(p.into()));
        }
        if let Some(nid_i) = crate::dom_wrapper::dom_node_nid(scope, this) {
            if let Some(lines) = ask_rects(scope, false, nid_i, 0, u32::MAX) {
                if !lines.is_empty() {
                    let fixed =
                        crate::webidl::dom::domcore_elem_box::is_node_viewport_fixed(scope, global, nid_i);
                    let rs = to_client_rects(scope, global, &lines, fixed);
                    rv.set(make_rect_list(scope, global, &rs));
                    return;
                }
            }
        }
        if let Some(orig) = orig_fn {
            if let Some(res) = orig.call(scope, this.into(), &[]) {
                if let Some(res_obj) = as_obj(res) {
                    if prop_u32(scope, res_obj, "length").unwrap_or(0) == 1 {
                        if let Some(r0) = res_obj.get_index(scope, 0).and_then(as_obj) {
                            let base = [
                                prop_f64(scope, r0, "left").unwrap_or(0.0),
                                prop_f64(scope, r0, "top").unwrap_or(0.0),
                                prop_f64(scope, r0, "width").unwrap_or(0.0),
                                prop_f64(scope, r0, "height").unwrap_or(0.0),
                            ];
                            if let Some(frags) = try_multicol_client_rects(scope, global, this, base) {
                                rv.set(make_rect_list(scope, global, &frags));
                                return;
                            }
                        }
                    }
                }
                rv.set(make_rect_list_from_val(scope, global, res));
                return;
            }
        }
        rv.set(make_rect_list(scope, global, &[]));
        return;
    }

    let fallback = orig_fn.and_then(|f| f.call(scope, this.into(), &[]));
    let Some(fb_v) = fallback else {
        rv.set(make_rect_list(scope, global, &[]));
        return;
    };
    let Some(fb_obj) = as_obj(fb_v) else {
        rv.set(make_rect_list(scope, global, &[]));
        return;
    };
    let len = prop_u32(scope, fb_obj, "length").unwrap_or(0);
    if len == 0 {
        rv.set(make_rect_list(scope, global, &[]));
        return;
    }
    let Some(r0_v) = fb_obj.get_index(scope, 0) else {
        rv.set(make_rect_list(scope, global, &[]));
        return;
    };
    let Some(r0) = as_obj(r0_v) else {
        rv.set(make_rect_list(scope, global, &[]));
        return;
    };
    let w = prop_f64(scope, r0, "width").unwrap_or(0.0);
    let h = prop_f64(scope, r0, "height").unwrap_or(0.0);
    let x = prop_f64(scope, r0, "x").unwrap_or(0.0);
    let y = prop_f64(scope, r0, "y").unwrap_or(0.0);
    if w == 0.0 && h == 0.0 && x == 0.0 && y == 0.0 {
        rv.set(make_rect_list(scope, global, &[]));
        return;
    }
    rv.set(make_rect_list_from_val(scope, global, fb_v));
});

fn rng_before(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    n: Local<'_, v8::Value>,
    o: i32,
    m: Local<'_, v8::Value>,
    p: i32,
) -> bool {
    let ov = v8::Integer::new(scope, o);
    let pv = v8::Integer::new(scope, p);
    call_global(scope, global, "_rngCmp", &[n, ov.into(), m, pv.into()])
        .and_then(|v| v.number_value(scope))
        .is_some_and(|c| c <= 0.0)
}

fn rng_text_len(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> i32 {
    let s = get_prop(scope, n, "data")
        .filter(|v| v.boolean_value(scope))
        .or_else(|| get_prop(scope, n, "nodeValue").filter(|v| v.boolean_value(scope)))
        .and_then(|v| v.to_string(scope));
    s.map(|x| x.length() as i32).unwrap_or(0)
}

fn rng_node_contained(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    n: Local<'_, v8::Object>,
    sc: Local<'_, v8::Value>,
    so: i32,
    ec: Local<'_, v8::Value>,
    eo: i32,
) -> bool {
    let Some(p) = get_prop(scope, n, "parentNode") else {
        return false;
    };
    if !p.boolean_value(scope) {
        return false;
    }
    let idx = call_global(scope, global, "_rngNodeIndex", &[n.into()])
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if idx < 0 {
        return false;
    }
    rng_before(scope, global, sc, so, p, idx) && rng_before(scope, global, p, idx + 1, ec, eo)
}

#[allow(clippy::too_many_arguments)]
fn walk_range_rects<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    n: Local<'_, v8::Object>,
    root: Local<'_, v8::Value>,
    sc: Local<'_, v8::Value>,
    so: i32,
    ec: Local<'_, v8::Value>,
    eo: i32,
    collapsed: bool,
    out: &mut Vec<Local<'s, v8::Value>>,
) {
    walk_range_rects_depth(
        scope, global, n, root, sc, so, ec, eo, collapsed, false, out, 0,
    );
}

#[allow(clippy::too_many_arguments)]
fn walk_range_rects_depth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    n: Local<'_, v8::Object>,
    root: Local<'_, v8::Value>,
    sc: Local<'_, v8::Value>,
    so: i32,
    ec: Local<'_, v8::Value>,
    eo: i32,
    collapsed: bool,
    ancestor_emitted_box: bool,
    out: &mut Vec<Local<'s, v8::Value>>,
    depth: usize,
) {
    if depth >= 256 || scope.is_execution_terminating() {
        return;
    }
    let nt = prop_i32(scope, n, "nodeType").unwrap_or(0);
    if nt == 3 || nt == 4 {
        let is_sc = n.strict_equals(sc);
        let is_ec = n.strict_equals(ec);
        let tlen = rng_text_len(scope, n);
        let from = if is_sc { so } else { 0 };
        let to = if is_ec { eo } else { tlen };
        if !is_sc && !rng_before(scope, global, sc, so, n.into(), 0) {
            return;
        }
        if !is_ec && !rng_before(scope, global, n.into(), tlen, ec, eo) {
            return;
        }
        if collapsed && !is_sc {
            return;
        }
        if let Some(nid_i) = crate::dom_wrapper::dom_node_nid(scope, n) {
            if let Some(rects) = ask_rects(scope, true, nid_i, from.max(0) as u32, to.max(0) as u32)
            {
                let fixed = crate::webidl::dom::domcore_elem_box::is_node_viewport_fixed(
                    scope, global, nid_i,
                );
                out.extend(to_client_rects(scope, global, &rects, fixed));
            }
        }
        return;
    }
    let mut child_ancestor_emitted = ancestor_emitted_box;
    if nt == 1
        && !ancestor_emitted_box
        && !n.strict_equals(root)
        && rng_node_contained(scope, global, n, sc, so, ec, eo)
    {
        if let Some(rs_v) = call_method(scope, n, "getClientRects", &[]) {
            if let Some(rs) = as_obj(rs_v) {
                let len = prop_u32(scope, rs, "length").unwrap_or(0).min(65_536);
                if len > 0 {
                    child_ancestor_emitted = true;
                }
                for i in 0..len {
                    if let Some(r) = rs.get_index(scope, i) {
                        out.push(r);
                    }
                }
            }
        }
    }
    if let Some(cn_v) = get_prop(scope, n, "childNodes") {
        if let Some(cn) = as_obj(cn_v) {
            let len = prop_u32(scope, cn, "length").unwrap_or(0).min(100_000);
            for i in 0..len {
                if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                    break;
                }
                if let Some(c_v) = cn.get_index(scope, i) {
                    if let Some(c) = as_obj(c_v) {
                        walk_range_rects_depth(
                            scope,
                            global,
                            c,
                            root,
                            sc,
                            so,
                            ec,
                            eo,
                            collapsed,
                            child_ancestor_emitted,
                            out,
                            depth + 1,
                        );
                    }
                }
            }
        }
    }
}

fn collect_range_rects<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    range: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Value>> {
    let mut out = Vec::new();
    let Some(sc) = get_prop(scope, range, "startContainer") else {
        return out;
    };
    let Some(ec) = get_prop(scope, range, "endContainer") else {
        return out;
    };
    if !sc.boolean_value(scope) || !ec.boolean_value(scope) {
        return out;
    }
    let so = prop_i32(scope, range, "startOffset").unwrap_or(0);
    let eo = prop_i32(scope, range, "endOffset").unwrap_or(0);
    let Some(root_v) = get_prop(scope, range, "commonAncestorContainer") else {
        return out;
    };
    let Some(root) = as_obj(root_v) else {
        return out;
    };
    let collapsed = prop_bool(scope, range, "collapsed");
    if collapsed {
        if let Some(sc_obj) = as_obj(sc) {
            if prop_i32(scope, sc_obj, "nodeType") == Some(3) {
                walk_range_rects(
                    scope, global, sc_obj, root_v, sc, so, ec, eo, true, &mut out,
                );
            }
        }
        return out;
    }
    let root_nt = prop_i32(scope, root, "nodeType").unwrap_or(0);
    if root_nt == 3 {
        walk_range_rects(scope, global, root, root_v, sc, so, ec, eo, false, &mut out);
    } else if let Some(cn_v) = get_prop(scope, root, "childNodes") {
        if let Some(cn) = as_obj(cn_v) {
            let len = prop_u32(scope, cn, "length").unwrap_or(0);
            for i in 0..len {
                if let Some(c_v) = cn.get_index(scope, i) {
                    if let Some(c) = as_obj(c_v) {
                        walk_range_rects(scope, global, c, root_v, sc, so, ec, eo, false, &mut out);
                    }
                }
            }
        }
    }
    out
}

webidl_cb!(fn cb_range_get_client_rects(scope, global, args, mut rv) {
    let this = args.this();
    if !crate::webidl::core::value_families::is_instance_of_global(
        scope,
        global,
        this.into(),
        "Range",
    ) {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    }
    let rs = collect_range_rects(scope, global, this);
    rv.set(make_rect_list(scope, global, &rs));
});

webidl_cb!(fn cb_range_get_bounding_client_rect(scope, global, args, mut rv) {
    let this = args.this();
    if !crate::webidl::core::value_families::is_instance_of_global(
        scope,
        global,
        this.into(),
        "Range",
    ) {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    }
    let rs = collect_range_rects(scope, global, this);
    if rs.is_empty() {
        rv.set(make_rect(scope, global, 0.0, 0.0, 0.0, 0.0));
        return;
    }
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for r_v in rs {
        if let Some(r) = as_obj(r_v) {
            let x = prop_f64(scope, r, "x").unwrap_or(0.0);
            let y = prop_f64(scope, r, "y").unwrap_or(0.0);
            let w = prop_f64(scope, r, "width").unwrap_or(0.0);
            let h = prop_f64(scope, r, "height").unwrap_or(0.0);
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x + w);
            y1 = y1.max(y + h);
        }
    }
    rv.set(make_rect(scope, global, x0, y0, x1 - x0, y1 - y0));
});

pub fn install_client_rects(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(el_proto) = proto_of(scope, global, "Element") {
        let orig = get_prop(scope, el_proto, "getClientRects")
            .unwrap_or_else(|| v8::undefined(scope).into());
        priv_set(scope, global, b"diting#s:orig_get_client_rects", orig);
        if let Some(f) = make_native_fn(scope, cb_el_get_client_rects, "getClientRects", 0, None) {
            let k = v8_str(scope, "getClientRects");
            let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
            desc.set_enumerable(false);
            desc.set_configurable(true);
            let _ = el_proto.define_property(scope, k.into(), &desc);
            mark_native(scope, global, f.into());
        }
    }

    if let Some(rng_proto) = proto_of(scope, global, "Range") {
        for (name, cb) in [
            ("getClientRects", cb_range_get_client_rects as RawCb),
            (
                "getBoundingClientRect",
                cb_range_get_bounding_client_rect as RawCb,
            ),
        ] {
            if let Some(f) = make_native_fn(scope, cb, name, 0, None) {
                let k = v8_str(scope, name);
                let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
                desc.set_enumerable(false);
                desc.set_configurable(true);
                let _ = rng_proto.define_property(scope, k.into(), &desc);
                mark_native(scope, global, f.into());
            }
        }
    }
}
