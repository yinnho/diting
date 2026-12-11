//! Classic (non-overlay) scrollbar properties: `scrollbar-width`,
//! `scrollbar-gutter`, `scrollbar-color` (css-scrollbars-1, css-overflow-4),
//! plus the post-solve [`UsedScrollbar`] annotation layout writes back.

use crate::computed::ComputedStyle;
use crate::geom::Color;

/// Thickness of a classic Chromium (Linux/Windows) scrollbar.
pub const SCROLLBAR_AUTO_PX: f32 = 15.0;
/// `scrollbar-width: thin`.
pub const SCROLLBAR_THIN_PX: f32 = 10.0;

/// `scrollbar-width` (non-inherited).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollbarWidth {
    #[default]
    Auto,
    Thin,
    None,
}

impl ScrollbarWidth {
    /// Reserved thickness in px (`none` draws and reserves nothing).
    pub fn px(self) -> f32 {
        match self {
            ScrollbarWidth::Auto => SCROLLBAR_AUTO_PX,
            ScrollbarWidth::Thin => SCROLLBAR_THIN_PX,
            ScrollbarWidth::None => 0.0,
        }
    }
}

/// `scrollbar-gutter` (non-inherited): `auto | stable && both-edges?`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScrollbarGutter {
    pub stable: bool,
    pub both_edges: bool,
}

/// What layout settled for one scroll container: the space reserved on each
/// physical edge, and which bars are actually present (painted), as opposed
/// to merely reserved by `scrollbar-gutter`. Written back onto the node's
/// computed style after the solve; the cascade never produces it.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct UsedScrollbar {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
    /// A vertical bar is present (on the left in an rtl box, else right).
    pub vertical: bool,
    /// A horizontal bar is present (bottom).
    pub horizontal: bool,
    /// Bar thickness (15 auto / 10 thin).
    pub thickness: f32,
}

impl UsedScrollbar {
    pub fn is_empty(&self) -> bool {
        self.left == 0.0
            && self.right == 0.0
            && self.top == 0.0
            && self.bottom == 0.0
            && !self.vertical
            && !self.horizontal
    }
}

impl ComputedStyle {
    /// Resolved `scrollbar-width` (`auto` when undeclared).
    pub fn scrollbar_width_kw(&self) -> ScrollbarWidth {
        self.scrollbar_width.unwrap_or_default()
    }

    /// Resolved `scrollbar-gutter` (`auto` when undeclared).
    pub fn scrollbar_gutter_kw(&self) -> ScrollbarGutter {
        self.scrollbar_gutter.unwrap_or_default()
    }
}

/// Apply one scrollbar declaration. `None` = not a scrollbar property.
pub(crate) fn apply_scrollbar(style: &mut ComputedStyle, name: &str, v: &str) -> Option<bool> {
    Some(match name {
        "scrollbar-width" => {
            style.scrollbar_width = match v.trim().to_ascii_lowercase().as_str() {
                "auto" => None,
                "thin" => Some(ScrollbarWidth::Thin),
                "none" => Some(ScrollbarWidth::None),
                _ => return Some(false),
            };
            true
        }
        "scrollbar-gutter" => {
            let lower = v.trim().to_ascii_lowercase();
            let mut stable = false;
            let mut both = false;
            let mut auto = false;
            for t in lower.split_whitespace() {
                match t {
                    "auto" => auto = true,
                    "stable" => stable = true,
                    "both-edges" => both = true,
                    _ => return Some(false),
                }
            }
            if (auto && (stable || both)) || (both && !stable) || (!auto && !stable) {
                return Some(false);
            }
            style.scrollbar_gutter = if stable {
                Some(ScrollbarGutter {
                    stable: true,
                    both_edges: both,
                })
            } else {
                None
            };
            true
        }
        "scrollbar-color" => {
            let lower = v.trim().to_ascii_lowercase();
            if lower == "auto" {
                style.scrollbar_color = None;
                return Some(true);
            }
            let parts = split_color_pair(v.trim());
            let (Some(thumb), Some(track)) = (
                parts.first().and_then(|p| crate::color::parse_color(p)),
                parts.get(1).and_then(|p| crate::color::parse_color(p)),
            ) else {
                return Some(false);
            };
            if parts.len() != 2 {
                return Some(false);
            }
            style.scrollbar_color = Some((thumb, track));
            true
        }
        _ => return None,
    })
}

/// Split `<color> <color>` on top-level whitespace (parens nest).
fn split_color_pair(v: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    for (i, ch) in v.char_indices() {
        match ch {
            '(' => {
                depth += 1;
                start.get_or_insert(i);
            }
            ')' => depth -= 1,
            c if c.is_whitespace() && depth == 0 => {
                if let Some(s) = start.take() {
                    out.push(&v[s..i]);
                }
            }
            _ => {
                start.get_or_insert(i);
            }
        }
    }
    if let Some(s) = start {
        out.push(&v[s..]);
    }
    out
}

/// Thumb/track colours as the painter uses them.
pub type ScrollbarColors = (Color, Color);
