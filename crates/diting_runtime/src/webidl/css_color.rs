//! Shared CSS Color 4 parser, 148-color named table, and CSSOM serializer
//! for `webidl/` (`getComputedStyle`, Canvas 2D, Web Animations).

use super::v8_util::parse_js_float_prefix;

/// Sorted CSS Color 4 named color table (148 named colors + `transparent`).
const NAMED_COLORS: &[(&str, [u8; 4])] = &[
    ("aliceblue", [240, 248, 255, 255]),
    ("antiquewhite", [250, 235, 215, 255]),
    ("aqua", [0, 255, 255, 255]),
    ("aquamarine", [127, 255, 212, 255]),
    ("azure", [240, 255, 255, 255]),
    ("beige", [245, 245, 220, 255]),
    ("bisque", [255, 228, 196, 255]),
    ("black", [0, 0, 0, 255]),
    ("blanchedalmond", [255, 235, 205, 255]),
    ("blue", [0, 0, 255, 255]),
    ("blueviolet", [138, 43, 226, 255]),
    ("brown", [165, 42, 42, 255]),
    ("burlywood", [222, 184, 135, 255]),
    ("cadetblue", [95, 158, 160, 255]),
    ("chartreuse", [127, 255, 0, 255]),
    ("chocolate", [210, 105, 30, 255]),
    ("coral", [255, 127, 80, 255]),
    ("cornflowerblue", [100, 149, 237, 255]),
    ("cornsilk", [255, 248, 220, 255]),
    ("crimson", [220, 20, 60, 255]),
    ("cyan", [0, 255, 255, 255]),
    ("darkblue", [0, 0, 139, 255]),
    ("darkcyan", [0, 139, 139, 255]),
    ("darkgoldenrod", [184, 134, 11, 255]),
    ("darkgray", [169, 169, 169, 255]),
    ("darkgreen", [0, 100, 0, 255]),
    ("darkgrey", [169, 169, 169, 255]),
    ("darkkhaki", [189, 183, 107, 255]),
    ("darkmagenta", [139, 0, 139, 255]),
    ("darkolivegreen", [85, 107, 47, 255]),
    ("darkorange", [255, 140, 0, 255]),
    ("darkorchid", [153, 50, 204, 255]),
    ("darkred", [139, 0, 0, 255]),
    ("darksalmon", [233, 150, 122, 255]),
    ("darkseagreen", [143, 188, 143, 255]),
    ("darkslateblue", [72, 61, 139, 255]),
    ("darkslategray", [47, 79, 79, 255]),
    ("darkslategrey", [47, 79, 79, 255]),
    ("darkturquoise", [0, 206, 209, 255]),
    ("darkviolet", [148, 0, 211, 255]),
    ("deeppink", [255, 20, 147, 255]),
    ("deepskyblue", [0, 191, 255, 255]),
    ("dimgray", [105, 105, 105, 255]),
    ("dimgrey", [105, 105, 105, 255]),
    ("dodgerblue", [30, 144, 255, 255]),
    ("firebrick", [178, 34, 34, 255]),
    ("floralwhite", [255, 250, 240, 255]),
    ("forestgreen", [34, 139, 34, 255]),
    ("fuchsia", [255, 0, 255, 255]),
    ("gainsboro", [220, 220, 220, 255]),
    ("ghostwhite", [248, 248, 255, 255]),
    ("gold", [255, 215, 0, 255]),
    ("goldenrod", [218, 165, 32, 255]),
    ("gray", [128, 128, 128, 255]),
    ("green", [0, 128, 0, 255]),
    ("greenyellow", [173, 255, 47, 255]),
    ("grey", [128, 128, 128, 255]),
    ("honeydew", [240, 255, 240, 255]),
    ("hotpink", [255, 105, 180, 255]),
    ("indianred", [205, 92, 92, 255]),
    ("indigo", [75, 0, 130, 255]),
    ("ivory", [255, 255, 240, 255]),
    ("khaki", [240, 230, 140, 255]),
    ("lavender", [230, 230, 250, 255]),
    ("lavenderblush", [255, 240, 245, 255]),
    ("lawngreen", [124, 252, 0, 255]),
    ("lemonchiffon", [255, 250, 205, 255]),
    ("lightblue", [173, 216, 230, 255]),
    ("lightcoral", [240, 128, 128, 255]),
    ("lightcyan", [224, 255, 255, 255]),
    ("lightgoldenrodyellow", [250, 250, 210, 255]),
    ("lightgray", [211, 211, 211, 255]),
    ("lightgreen", [144, 238, 144, 255]),
    ("lightgrey", [211, 211, 211, 255]),
    ("lightpink", [255, 182, 193, 255]),
    ("lightsalmon", [255, 160, 122, 255]),
    ("lightseagreen", [32, 178, 170, 255]),
    ("lightskyblue", [135, 206, 250, 255]),
    ("lightslategray", [119, 136, 153, 255]),
    ("lightslategrey", [119, 136, 153, 255]),
    ("lightsteelblue", [176, 196, 222, 255]),
    ("lightyellow", [255, 255, 224, 255]),
    ("lime", [0, 255, 0, 255]),
    ("limegreen", [50, 205, 50, 255]),
    ("linen", [250, 240, 230, 255]),
    ("magenta", [255, 0, 255, 255]),
    ("maroon", [128, 0, 0, 255]),
    ("mediumaquamarine", [102, 205, 170, 255]),
    ("mediumblue", [0, 0, 205, 255]),
    ("mediumorchid", [186, 85, 211, 255]),
    ("mediumpurple", [147, 112, 219, 255]),
    ("mediumseagreen", [60, 179, 113, 255]),
    ("mediumslateblue", [123, 104, 238, 255]),
    ("mediumspringgreen", [0, 250, 154, 255]),
    ("mediumturquoise", [72, 209, 204, 255]),
    ("mediumvioletred", [199, 21, 133, 255]),
    ("midnightblue", [25, 25, 112, 255]),
    ("mintcream", [245, 255, 250, 255]),
    ("mistyrose", [255, 228, 225, 255]),
    ("moccasin", [255, 228, 181, 255]),
    ("navajowhite", [255, 222, 173, 255]),
    ("navy", [0, 0, 128, 255]),
    ("oldlace", [253, 245, 230, 255]),
    ("olive", [128, 128, 0, 255]),
    ("olivedrab", [107, 142, 35, 255]),
    ("orange", [255, 165, 0, 255]),
    ("orangered", [255, 69, 0, 255]),
    ("orchid", [218, 112, 214, 255]),
    ("palegoldenrod", [238, 232, 170, 255]),
    ("palegreen", [152, 251, 152, 255]),
    ("paleturquoise", [175, 238, 238, 255]),
    ("palevioletred", [219, 112, 147, 255]),
    ("papayawhip", [255, 239, 213, 255]),
    ("peachpuff", [255, 218, 185, 255]),
    ("peru", [205, 133, 63, 255]),
    ("pink", [255, 192, 203, 255]),
    ("plum", [221, 160, 221, 255]),
    ("powderblue", [176, 224, 230, 255]),
    ("purple", [128, 0, 128, 255]),
    ("rebeccapurple", [102, 51, 153, 255]),
    ("red", [255, 0, 0, 255]),
    ("rosybrown", [188, 143, 143, 255]),
    ("royalblue", [65, 105, 225, 255]),
    ("saddlebrown", [139, 69, 19, 255]),
    ("salmon", [250, 128, 114, 255]),
    ("sandybrown", [244, 164, 96, 255]),
    ("seagreen", [46, 139, 87, 255]),
    ("seashell", [255, 245, 238, 255]),
    ("sienna", [160, 82, 45, 255]),
    ("silver", [192, 192, 192, 255]),
    ("skyblue", [135, 206, 235, 255]),
    ("slateblue", [106, 90, 205, 255]),
    ("slategray", [112, 128, 144, 255]),
    ("slategrey", [112, 128, 144, 255]),
    ("snow", [255, 250, 250, 255]),
    ("springgreen", [0, 255, 127, 255]),
    ("steelblue", [70, 130, 180, 255]),
    ("tan", [210, 180, 140, 255]),
    ("teal", [0, 128, 128, 255]),
    ("thistle", [216, 191, 216, 255]),
    ("tomato", [255, 99, 71, 255]),
    ("transparent", [0, 0, 0, 0]),
    ("turquoise", [64, 224, 208, 255]),
    ("violet", [238, 130, 238, 255]),
    ("wheat", [245, 222, 179, 255]),
    ("white", [255, 255, 255, 255]),
    ("whitesmoke", [245, 245, 245, 255]),
    ("yellow", [255, 255, 0, 255]),
    ("yellowgreen", [154, 205, 50, 255]),
];

#[inline]
pub(super) fn js_round(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    (x + 0.5).floor()
}

#[inline]
fn parse_finite_prefix(s: &str) -> Option<f64> {
    let n = parse_js_float_prefix(s);
    n.is_finite().then_some(n)
}

#[inline]
pub(super) fn named_color(lower: &str) -> Option<[u8; 4]> {
    NAMED_COLORS
        .binary_search_by_key(&lower, |&(k, _)| k)
        .ok()
        .map(|i| NAMED_COLORS[i].1)
}

pub(super) fn format_cssom_color(c: [u8; 4]) -> String {
    let [r, g, b, a] = c;
    if a == 255 {
        return format!("rgb({r}, {g}, {b})");
    }
    let exact = f64::from(a) / 255.0;
    let two = js_round(exact * 100.0) / 100.0;
    let mut s = if js_round(two * 255.0) as i32 == i32::from(a) {
        format!("{two:.2}")
    } else {
        format!("{exact:.3}")
    };
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s.is_empty() {
        s.push('0');
    }
    format!("rgba({r}, {g}, {b}, {s})")
}

fn chan255(tok: &str) -> Option<u8> {
    if tok == "none" {
        return Some(0);
    }
    let n = parse_finite_prefix(tok)?;
    let scaled = if tok.ends_with('%') {
        n * 255.0 / 100.0
    } else {
        n
    };
    Some(js_round(scaled).clamp(0.0, 255.0) as u8)
}

fn alpha255(tok: Option<&str>) -> Option<u8> {
    let Some(raw) = tok else {
        return Some(255);
    };
    let t = raw.trim();
    if t.is_empty() {
        return Some(255);
    }
    if t == "none" {
        return Some(0);
    }
    let n = parse_finite_prefix(t)?;
    let scaled = if t.ends_with('%') {
        n * 255.0 / 100.0
    } else {
        n * 255.0
    };
    Some(js_round(scaled).clamp(0.0, 255.0) as u8)
}

fn parse_hex_color(s: &str) -> Option<[u8; 4]> {
    let h = s.strip_prefix('#')?;
    if h.is_empty() || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match h.len() {
        3 | 4 => {
            let d = |i: usize| u8::from_str_radix(&h[i..i + 1], 16).ok().map(|v| v * 17);
            let a = if h.len() == 4 { d(3)? } else { 255 };
            Some([d(0)?, d(1)?, d(2)?, a])
        }
        6 | 8 => {
            let d = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
            let a = if h.len() == 8 { d(6)? } else { 255 };
            Some([d(0)?, d(2)?, d(4)?, a])
        }
        _ => None,
    }
}

fn split_color_fn(body: &str) -> (Vec<&str>, Option<&str>) {
    let (head, alpha) = match body.find('/') {
        Some(idx) => (&body[..idx], Some(&body[idx + 1..])),
        None => (body, None),
    };
    let ch: Vec<&str> = head
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .collect();
    (ch, alpha)
}

fn parse_rgb_fn(s: &str) -> Option<[u8; 4]> {
    let body = s
        .strip_prefix("rgba(")
        .or_else(|| s.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    if body.contains(')') {
        return None;
    }
    let (ch, alpha_tok) = split_color_fn(body);
    if ch.len() != 3 && !(ch.len() == 4 && alpha_tok.is_none()) {
        return None;
    }
    let (r, g, b) = (chan255(ch[0])?, chan255(ch[1])?, chan255(ch[2])?);
    let a = if ch.len() == 4 {
        alpha255(Some(ch[3]))?
    } else {
        alpha255(alpha_tok)?
    };
    Some([r, g, b, a])
}

fn parse_hsl_fn(s: &str) -> Option<[u8; 4]> {
    let body = s
        .strip_prefix("hsla(")
        .or_else(|| s.strip_prefix("hsl("))?
        .strip_suffix(')')?;
    if body.contains(')') {
        return None;
    }
    let (ch, alpha_tok) = split_color_fn(body);
    if ch.len() != 3 && !(ch.len() == 4 && alpha_tok.is_none()) {
        return None;
    }
    let mut h = if ch[0] == "none" {
        0.0
    } else if ch[0].ends_with("turn") {
        parse_finite_prefix(ch[0])? * 360.0
    } else {
        parse_finite_prefix(ch[0])?
    };
    let pct_or_none = |tok: &str| -> Option<f64> {
        if tok == "none" {
            return Some(0.0);
        }
        Some(parse_finite_prefix(tok)?.clamp(0.0, 100.0) / 100.0)
    };
    let sat = pct_or_none(ch[1])?;
    let lig = pct_or_none(ch[2])?;
    let a = if ch.len() == 4 {
        alpha255(Some(ch[3]))?
    } else {
        alpha255(alpha_tok)?
    };
    h = ((h % 360.0) + 360.0) % 360.0;
    let c = (1.0 - (2.0 * lig - 1.0).abs()) * sat;
    let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
    let m = lig - c / 2.0;
    let (r, g, b) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    Some([
        js_round((r + m) * 255.0).clamp(0.0, 255.0) as u8,
        js_round((g + m) * 255.0).clamp(0.0, 255.0) as u8,
        js_round((b + m) * 255.0).clamp(0.0, 255.0) as u8,
        a,
    ])
}

/// Parse any CSS named/hex/rgb/rgba/hsl/hsla color into `[r, g, b, a]` (0..=255).
/// Returns `None` on empty, `currentcolor`, or invalid syntax.
pub(super) fn parse_color_rgba8(raw: &str) -> Option<[u8; 4]> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s == "currentcolor" {
        return None;
    }
    named_color(&s)
        .or_else(|| parse_hex_color(&s))
        .or_else(|| parse_rgb_fn(&s))
        .or_else(|| parse_hsl_fn(&s))
}

/// Normalize a CSS color string to CSSOM `rgb(...)` / `rgba(...)` form.
pub(super) fn css_computed_color(raw: &str) -> Option<String> {
    parse_color_rgba8(raw).map(format_cssom_color)
}

/// Canvas 2D color parser: empty/`none` -> transparent black; invalid -> opaque black.
pub(super) fn parse_canvas_color(raw: &str) -> [u8; 4] {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return [0, 0, 0, 0];
    }
    parse_color_rgba8(trimmed).unwrap_or([0, 0, 0, 255])
}
