//! Small shared SVG/text helpers for the docgen family adapters.
//!
//! The adapters differ in geometry and semantics; byte escaping and the
//! fixed-column text fit law do not. Keeping those two here stops four
//! family renderers from drifting on identical utility code.

use super::spec::text_units;

/// 0.6px advance per text unit per px of font size, in tenths.
pub(super) const TEXT_WIDTH_FACTOR: i32 = 6;

/// Fit a single text line inside `available` tenths-of-pixels, clamped to
/// the family's preferred/minimum font sizes.
pub(super) fn fitted_font(text: &str, available: i32, preferred: i32, minimum: i32) -> i32 {
    let units = (text_units(text) as i64).max(1);
    let denom = units.saturating_mul(i64::from(TEXT_WIDTH_FACTOR)).max(1);
    let by_width = i64::from(available).saturating_mul(10) / denom;
    let clamped = by_width.clamp(i64::from(minimum), i64::from(preferred));
    clamped as i32
}

/// XML-escape text after flattening control whitespace to spaces.
pub(super) fn esc(s: &str) -> String {
    super::shell::html_escape(&s.replace(['\n', '\r', '\t'], " "))
}
