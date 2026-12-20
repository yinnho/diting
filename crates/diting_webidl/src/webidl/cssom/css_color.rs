//! Shared CSS Color 4 adapter and CSSOM serializer for `diting_webidl`
//! (`getComputedStyle`, Canvas 2D, Web Animations), backed directly by
//! [`diting_css::parse_color`] (zero duplicate color parser or named table).

#[inline]
pub(crate) fn js_round(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    (x + 0.5).floor()
}

pub(crate) fn format_cssom_color(c: [u8; 4]) -> String {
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

/// Parse any CSS Color 4 named/hex/rgb/hsl/hwb/lab/oklch/color-mix value into
/// `[r, g, b, a]` (0..=255). Returns `None` on empty, `currentcolor`, or invalid.
#[inline]
pub(crate) fn parse_color_rgba8(raw: &str) -> Option<[u8; 4]> {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("currentcolor") {
        return None;
    }
    let c = diting_css::parse_color(s)?;
    Some([c.0, c.1, c.2, c.3])
}

/// Normalize a CSS color string to CSSOM `rgb(...)` / `rgba(...)` form.
#[inline]
pub(crate) fn css_computed_color(raw: &str) -> Option<String> {
    parse_color_rgba8(raw).map(format_cssom_color)
}

/// Canvas 2D color parser: empty/`none` -> transparent black; invalid -> opaque black.
#[inline]
pub(crate) fn parse_canvas_color(raw: &str) -> [u8; 4] {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return [0, 0, 0, 0];
    }
    parse_color_rgba8(trimmed).unwrap_or([0, 0, 0, 255])
}
