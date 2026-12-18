//! Phase D1f: CSS.registerProperty and Element/Range client rects.
//!
//! Replaces:
//! - `css_register.js`
//! - `client_rects.js`

use regex::Regex;
use std::sync::OnceLock;
use v8::{self, Local};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, proto_of, read_patch_slot};

pub(crate) fn css_rects_d1f_external_refs() -> [RawCb; 5] {
    [
        cb_custom_prop_initial,
        cb_css_register_property,
        cb_el_get_client_rects,
        cb_range_get_client_rects,
        cb_range_get_bounding_client_rect,
    ]
}

use super::v8_util::{
    as_arr, as_fn, as_map, as_obj, idx_f64, mark_native_val as mark_native, prop_bool, prop_f64,
    prop_i32, prop_obj, prop_to_str, prop_u32, set_prop_f64, webidl_cb,
};

// ============================================================================
// 1. css_register.js
// ============================================================================

struct CssSyntaxMatchers {
    number: Regex,
    integer: Regex,
    percentage: Regex,
    length: Regex,
    length_percentage: Regex,
    angle: Regex,
    time: Regex,
    resolution: Regex,
    color: Regex,
    image: Regex,
    url: Regex,
    transform_fn: Regex,
    transform_list: Regex,
    rel_unit: Regex,
    css_wide: Regex,
    calc_re: Regex,
    var_re: Regex,
    syntax_tag: Regex,
}

fn syntax_matchers() -> &'static CssSyntaxMatchers {
    static CELL: OnceLock<CssSyntaxMatchers> = OnceLock::new();
    CELL.get_or_init(|| {
        let num = r"[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?";
        CssSyntaxMatchers {
            number: Regex::new(&format!("^(?i){num}$")).unwrap(),
            integer: Regex::new(r"^[+-]?\d+$").unwrap(),
            percentage: Regex::new(&format!("^(?i){num}%$")).unwrap(),
            length: Regex::new(&format!(
                "^(?i)(?:{num}(?:px|cm|mm|q|in|pt|pc|vw|vh|vi|vb|vmin|vmax|svw|svh|svi|svb|svmin|svmax|lvw|lvh|lvi|lvb|lvmin|lvmax|dvw|dvh|dvi|dvb|dvmin|dvmax)|0)$"
            ))
            .unwrap(),
            length_percentage: Regex::new(&format!(
                "^(?i)(?:{num}(?:px|cm|mm|q|in|pt|pc|vw|vh|vi|vb|vmin|vmax|svw|svh|svi|svb|svmin|svmax|lvw|lvh|lvi|lvb|lvmin|lvmax|dvw|dvh|dvi|dvb|dvmin|dvmax|%)|0)$"
            ))
            .unwrap(),
            angle: Regex::new(&format!("^(?i)(?:{num}(?:deg|grad|rad|turn)|0)$")).unwrap(),
            time: Regex::new(&format!("^(?i){num}(?:s|ms)$")).unwrap(),
            resolution: Regex::new(&format!("^(?i){num}(?:dpi|dpcm|dppx|x)$")).unwrap(),
            color: Regex::new(
                r"^(?i)(?:#[0-9a-f]{3,8}|[a-z]+|(?:rgb|hsl|hwb|lab|lch|oklab|oklch|color|contrast-color|color-mix|light-dark)a?\(.*\))$",
            )
            .unwrap(),
            image: Regex::new(
                r"^(?i)(?:url|image-set|(?:repeating-)?(?:linear|radial|conic)-gradient)\(.*\)$",
            )
            .unwrap(),
            url: Regex::new(r"^(?i)url\(.*\)$").unwrap(),
            transform_fn: Regex::new(r"^(?i)[a-z0-9]+\(.*\)$").unwrap(),
            transform_list: Regex::new(r"^(?i)(?:[a-z0-9]+\(.*\)\s*)+$").unwrap(),
            rel_unit: Regex::new(
                r"(?i)(?:^|[\d.])(?:em|rem|ex|rex|cap|rcap|ch|rch|ic|ric|lh|rlh|cqw|cqh|cqi|cqb|cqmin|cqmax)(?:$|[^a-z0-9_-])",
            )
            .unwrap(),
            css_wide: Regex::new(r"^(?i)(?:initial|inherit|unset|revert|revert-layer)$").unwrap(),
            calc_re: Regex::new(r"^(?i)calc\(.*\)$").unwrap(),
            var_re: Regex::new(r"(?i)var\(").unwrap(),
            syntax_tag: Regex::new(r"^<([a-z-]+)>([+#]?)$").unwrap(),
        }
    })
}

fn is_custom_ident(s: &str) -> bool {
    if s.starts_with("--") {
        return s.chars().all(|c| {
            c == '_'
                || c == '-'
                || c.is_ascii_alphanumeric()
                || ('\u{0080}'..='\u{FFFD}').contains(&c)
        });
    }
    let mut chars = s.chars().peekable();
    if chars.peek() == Some(&'-') {
        chars.next();
    }
    let Some(first) = chars.next() else {
        return false;
    };
    let ok_first =
        first == '_' || first.is_ascii_alphabetic() || ('\u{0080}'..='\u{FFFD}').contains(&first);
    if !ok_first {
        return false;
    }
    chars.all(|c| {
        c == '_' || c == '-' || c.is_ascii_alphanumeric() || ('\u{0080}'..='\u{FFFD}').contains(&c)
    })
}

fn type_test(ty: &str, val: &str) -> bool {
    let m = syntax_matchers();
    match ty {
        "number" => m.number.is_match(val),
        "integer" => m.integer.is_match(val),
        "percentage" => m.percentage.is_match(val),
        "length" => m.length.is_match(val),
        "length-percentage" => m.length_percentage.is_match(val),
        "angle" => m.angle.is_match(val),
        "time" => m.time.is_match(val),
        "resolution" => m.resolution.is_match(val),
        "color" => m.color.is_match(val),
        "custom-ident" => is_custom_ident(val),
        "image" => m.image.is_match(val),
        "url" => m.url.is_match(val),
        "transform-function" => m.transform_fn.is_match(val),
        "transform-list" => m.transform_list.is_match(val),
        _ => false,
    }
}

fn is_known_type(ty: &str) -> bool {
    matches!(
        ty,
        "number"
            | "integer"
            | "percentage"
            | "length"
            | "length-percentage"
            | "angle"
            | "time"
            | "resolution"
            | "color"
            | "custom-ident"
            | "image"
            | "url"
            | "transform-function"
            | "transform-list"
    )
}

enum SyntaxAlt<'a> {
    Type { ty: &'a str, mult: &'a str },
    Literal(&'a str),
}

enum ParsedSyntax<'a> {
    Universal,
    Alts(Vec<SyntaxAlt<'a>>),
}

fn parse_syntax(s: &str) -> Option<ParsedSyntax<'_>> {
    let trimmed = s.trim();
    if trimmed == "*" {
        return Some(ParsedSyntax::Universal);
    }
    if trimmed.is_empty() {
        return None;
    }
    let m = syntax_matchers();
    let mut alts = Vec::new();
    for part in trimmed.split('|') {
        let p = part.trim();
        if let Some(cap) = m.syntax_tag.captures(p) {
            let ty = cap.get(1)?.as_str();
            let mult = cap.get(2)?.as_str();
            if !is_known_type(ty) {
                return None;
            }
            if !mult.is_empty() && ty == "transform-list" {
                return None;
            }
            alts.push(SyntaxAlt::Type { ty, mult });
        } else if is_custom_ident(p) && !m.css_wide.is_match(p) {
            alts.push(SyntaxAlt::Literal(p));
        } else {
            return None;
        }
    }
    Some(ParsedSyntax::Alts(alts))
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            ',' if depth == 0 => {
                out.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(s[start..].trim());
    out
}

fn split_top_level_ws(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    for (i, c) in s.char_indices() {
        match c {
            '(' => {
                depth += 1;
                if start.is_none() {
                    start = Some(i);
                }
            }
            ')' => depth = (depth - 1).max(0),
            c if depth == 0 && c.is_whitespace() => {
                if let Some(st) = start.take() {
                    out.push(&s[st..i]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    out
}

fn matches_syntax(alts: &[SyntaxAlt<'_>], value: &str) -> bool {
    let m = syntax_matchers();
    alts.iter().any(|a| match a {
        SyntaxAlt::Literal(lit) => value == *lit,
        SyntaxAlt::Type { ty, mult } => {
            if mult.is_empty() {
                type_test(ty, value) || m.calc_re.is_match(value)
            } else if *mult == "#" {
                let items = split_top_level_commas(value);
                !items.is_empty()
                    && items
                        .iter()
                        .all(|it| type_test(ty, it) || m.calc_re.is_match(it))
            } else {
                let items = split_top_level_ws(value);
                !items.is_empty()
                    && items
                        .iter()
                        .all(|it| type_test(ty, it) || m.calc_re.is_match(it))
            }
        }
    })
}

webidl_cb!(fn cb_custom_prop_initial(scope, global, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(map_v) = read_patch_slot(scope, global, slot) {
        if let Some(map) = as_map(map_v) {
            if let Some(entry_v) = map.get(scope, args.get(0)) {
                if let Some(entry) = as_obj(entry_v) {
                    if let Some(init) = get_prop(scope, entry, "initial") {
                        rv.set(init);
                        return;
                    }
                }
            }
        }
    }
    rv.set_undefined();
});

webidl_cb!(fn cb_css_register_property(scope, global, args) {
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'registerProperty' on 'CSS': 1 argument required, but only 0 present.",
        );
        return;
    }
    let def_v = args.get(0);
    if def_v.is_null() || (!def_v.is_object() && !def_v.is_function()) {
        throw_type_error(
            scope,
            "Failed to execute 'registerProperty' on 'CSS': The provided value is not of type 'PropertyDefinition'.",
        );
        return;
    }
    let Some(def) = as_obj(def_v) else {
        return;
    };
    let Some(inherits_v) = get_prop(scope, def, "inherits") else {
        return;
    };
    if inherits_v.is_undefined() {
        throw_type_error(
            scope,
            "Failed to execute 'registerProperty' on 'CSS': Failed to read the 'inherits' property from 'PropertyDefinition': Required member is undefined.",
        );
        return;
    }
    let inherits = inherits_v.boolean_value(scope);
    let Some(name_v) = get_prop(scope, def, "name") else {
        return;
    };
    if name_v.is_undefined() {
        throw_type_error(
            scope,
            "Failed to execute 'registerProperty' on 'CSS': Failed to read the 'name' property from 'PropertyDefinition': Required member is undefined.",
        );
        return;
    }
    let Some(name_s) = name_v.to_string(scope) else {
        return;
    };
    let name = name_s.to_rust_string_lossy(scope);

    let Some(syntax_v) = get_prop(scope, def, "syntax") else {
        return;
    };
    let syntax = if syntax_v.is_undefined() {
        "*".to_string()
    } else {
        let Some(ss) = syntax_v.to_string(scope) else {
            return;
        };
        ss.to_rust_string_lossy(scope)
    };

    let m = syntax_matchers();
    if !name.starts_with("--") || name.len() <= 2 {
        throw_dom_exception(
            scope,
            "Failed to execute 'registerProperty' on 'CSS': Custom property names must start with '--'.",
            "SyntaxError",
        );
        return;
    }

    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(map) = read_patch_slot(scope, global, slot).and_then(as_map) else {
        return;
    };
    let name_js = v8_str(scope, &name);
    if map.has(scope, name_js.into()) == Some(true) {
        throw_dom_exception(
            scope,
            "Failed to execute 'registerProperty' on 'CSS': The name provided has already been registered.",
            "InvalidModificationError",
        );
        return;
    }

    let Some(parsed) = parse_syntax(&syntax) else {
        throw_dom_exception(
            scope,
            "Failed to execute 'registerProperty' on 'CSS': The syntax provided is not a valid custom property syntax.",
            "SyntaxError",
        );
        return;
    };

    let Some(init_v) = get_prop(scope, def, "initialValue") else {
        return;
    };
    let init_opt = if init_v.is_undefined() {
        None
    } else {
        let Some(is) = init_v.to_string(scope) else {
            return;
        };
        Some(is.to_rust_string_lossy(scope).trim().to_string())
    };

    let initial = match parsed {
        ParsedSyntax::Universal => init_opt.unwrap_or_default(),
        ParsedSyntax::Alts(alts) => {
            let Some(iv) = init_opt else {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'registerProperty' on 'CSS': An initialValue must be provided if the syntax is not '*'.",
                    "SyntaxError",
                );
                return;
            };
            if m.css_wide.is_match(&iv) || m.var_re.is_match(&iv) || !matches_syntax(&alts, &iv) {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'registerProperty' on 'CSS': The initial value provided does not parse for the given syntax.",
                    "SyntaxError",
                );
                return;
            }
            let has_length = alts
                .iter()
                .any(|a| matches!(a, SyntaxAlt::Type { ty: "length", .. }));
            if m.rel_unit.is_match(&iv) || (iv.ends_with('%') && has_length) {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'registerProperty' on 'CSS': The initial value provided is not computationally independent.",
                    "SyntaxError",
                );
                return;
            }
            iv
        }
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
    let cur_ep = prop_f64(scope, global, "_ditingMutationEpoch").unwrap_or(0.0);
    set_prop_f64(scope, global, "_ditingMutationEpoch", cur_ep + 1.0);
});

pub fn install_css_register(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let reg = v8::Map::new(scope);
    let pk = v8_str(scope, "diting:css_reg_map");
    let pkey = v8::Private::for_api(scope, Some(pk));
    let _ = global.set_private(scope, pkey, reg.into());
    let reg_slot = alloc_patch_slot(scope, global, reg.into());
    let reg_smi = v8::Integer::new(scope, reg_slot);

    if let Some(f) = make_native_fn(
        scope,
        cb_custom_prop_initial,
        "__customPropInitial",
        1,
        Some(reg_smi.into()),
    ) {
        set_prop(scope, global, "__customPropInitial", f.into());
    }
    if let Some(css_v) = get_prop(scope, global, "CSS") {
        if let Some(css_obj) = as_obj(css_v) {
            if let Some(f) = make_native_fn(
                scope,
                cb_css_register_property,
                "registerProperty",
                1,
                Some(reg_smi.into()),
            ) {
                set_prop(scope, css_obj, "registerProperty", f.into());
                mark_native(scope, global, f.into());
            }
        }
    }
}

// ============================================================================
// 2. client_rects.js
// ============================================================================

fn get_scroll_xy(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> (f64, f64) {
    let nid = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "documentElement"))
        .and_then(as_obj)
        .and_then(|r| get_prop(scope, r, "_nid"))
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if let Some(ops_v) = get_prop(scope, global, "_OPS") {
        if let Some(ops) = as_obj(ops_v) {
            let nid_v = v8::Integer::new(scope, nid);
            let t = v8::Boolean::new(scope, true);
            let sx = call_method(scope, ops, "op_get_scroll_x", &[nid_v.into(), t.into()])
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let sy = call_method(scope, ops, "op_get_scroll_y", &[nid_v.into(), t.into()])
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            return (sx, sy);
        }
    }
    (0.0, 0.0)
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

fn ask_rects(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cmd: &str,
    nid: Local<'_, v8::Value>,
    arg: &str,
) -> Option<Vec<[f64; 4]>> {
    v8::tc_scope!(let tc, scope);
    let cmd_v = v8_str(tc, cmd);
    let nid_s = nid.to_string(tc)?;
    let arg_v = v8_str(tc, arg);
    let raw = call_global(
        tc,
        global,
        "_domRaw",
        &[cmd_v.into(), nid_s.into(), arg_v.into()],
    );
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    let raw = raw?;
    let val = if raw.is_string() {
        let s = raw.to_string(tc)?;
        let parsed = v8::json::parse(tc, s);
        if tc.has_caught() {
            tc.reset();
            return None;
        }
        parsed?
    } else {
        raw
    };
    if let Some(arr) = as_arr(val) {
        let mut out = Vec::with_capacity(arr.length() as usize);
        for i in 0..arr.length() {
            if let Some(rv) = arr.get_index(tc, i) {
                if let Some(r) = as_arr(rv) {
                    let x = idx_f64(tc, r, 0).unwrap_or(0.0);
                    let y = idx_f64(tc, r, 1).unwrap_or(0.0);
                    let w = idx_f64(tc, r, 2).unwrap_or(0.0);
                    let h = idx_f64(tc, r, 3).unwrap_or(0.0);
                    out.push([x, y, w, h]);
                }
            }
        }
        return Some(out);
    }
    None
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
        .map(|r| make_rect(scope, global, r[0] - sx, r[1] - sy, r[2], r[3]))
        .collect()
}

fn make_rect_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    items: &[Local<'s, v8::Value>],
) -> Local<'s, v8::Value> {
    let arr = v8::Array::new_with_elements(scope, items);
    call_global(scope, global, "__diting_mkRectList", &[arr.into()]).unwrap_or_else(|| arr.into())
}

fn make_rect_list_from_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    call_global(scope, global, "__diting_mkRectList", &[val]).unwrap_or(val)
}

webidl_cb!(fn cb_el_get_client_rects(scope, global, args, mut rv) {
    let this = args.this();
    let orig_slot = args.data().int32_value(scope).unwrap_or(-1);
    let orig_fn = read_patch_slot(scope, global, orig_slot).and_then(as_fn);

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
                    if disp == "none" {
                        rv.set(make_rect_list(scope, global, &[]));
                        return;
                    }
                }
            }
            cur = prop_obj(scope, p, "parentElement").filter(|next| !next.strict_equals(p.into()));
        }
        if let Some(nid) = get_prop(scope, this, "_nid") {
            if !nid.is_null_or_undefined() {
                if let Some(lines) = ask_rects(scope, global, "elem_rects", nid, "") {
                    if !lines.is_empty() {
                        let fixed = nid.int32_value(scope).is_some_and(|id| {
                            super::domcore_elem_box_d2::is_node_viewport_fixed(scope, global, id)
                        });
                        let rs = to_client_rects(scope, global, &lines, fixed);
                        rv.set(make_rect_list(scope, global, &rs));
                        return;
                    }
                }
            }
        }
        if let Some(orig) = orig_fn {
            if let Some(res) = orig.call(scope, this.into(), &[]) {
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
    walk_range_rects_depth(scope, global, n, root, sc, so, ec, eo, collapsed, out, 0);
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
        if let Some(nid) = get_prop(scope, n, "_nid") {
            let arg = format!("{from},{to}");
            if let Some(rects) = ask_rects(scope, global, "text_rects", nid, &arg) {
                let fixed = nid.int32_value(scope).is_some_and(|id| {
                    super::domcore_elem_box_d2::is_node_viewport_fixed(scope, global, id)
                });
                out.extend(to_client_rects(scope, global, &rects, fixed));
            }
        }
        return;
    }
    if nt == 1 && !n.strict_equals(root) && rng_node_contained(scope, global, n, sc, so, ec, eo) {
        let parent_contained = prop_obj(scope, n, "parentNode").is_some_and(|p| {
            !p.strict_equals(root) && rng_node_contained(scope, global, p, sc, so, ec, eo)
        });
        if !parent_contained {
            if let Some(rs_v) = call_method(scope, n, "getClientRects", &[]) {
                if let Some(rs) = as_obj(rs_v) {
                    let len = prop_u32(scope, rs, "length").unwrap_or(0).min(65_536);
                    for i in 0..len {
                        if let Some(r) = rs.get_index(scope, i) {
                            out.push(r);
                        }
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
    let rs = collect_range_rects(scope, global, args.this());
    rv.set(make_rect_list(scope, global, &rs));
});

webidl_cb!(fn cb_range_get_bounding_client_rect(scope, global, args, mut rv) {
    let rs = collect_range_rects(scope, global, args.this());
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
        let orig_slot = alloc_patch_slot(scope, global, orig);
        let orig_smi = v8::Integer::new(scope, orig_slot);
        if let Some(f) = make_native_fn(
            scope,
            cb_el_get_client_rects,
            "getClientRects",
            0,
            Some(orig_smi.into()),
        ) {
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
