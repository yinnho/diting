//! Border shorthand and per-side longhand declaration applier (`border`,
//! `border-{top,right,bottom,left}`, `border-width`, `border-style`,
//! `border-color`, and their per-side longhands).

use crate::apply_decl::scheme_dark_of;
use crate::color;
use crate::color_modern::ModernColor;
use crate::computed::ComputedStyle;
use crate::geom::{Color, FontCtx, Length, Sides};
use crate::len_parse::{css_len, expand_sides, split_sides};
use crate::style_kw::{border_style_kw, BorderStyle, BorderStyleKw};

/// Apply `border` / `border-*` shorthand or longhand declaration onto `style`.
/// Returns `None` if `name` is not a border property handled here.
pub(crate) fn apply_border_prop(
    style: &mut ComputedStyle,
    name: &str,
    v: &str,
    fonts: &FontCtx,
) -> Option<bool> {
    let len = |val: &str| css_len(val, fonts);
    Some(match name {
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => {
            let mut width: Option<Length> = None;
            let mut line: Option<Option<BorderStyle>> = None;
            let mut color: Option<Color> = None;
            let mut color_modern: Option<ModernColor> = None;
            for tok in split_sides(v) {
                let w = len(tok).or(match tok {
                    "thin" => Some(Length::Px(1.0)),
                    "medium" => Some(Length::Px(3.0)),
                    "thick" => Some(Length::Px(5.0)),
                    _ => None,
                });
                if let Some(l) = w {
                    width = Some(l);
                    continue;
                }
                match border_style_kw(tok) {
                    BorderStyleKw::Line(bs) => line = Some(Some(bs)),
                    BorderStyleKw::NoBorder => line = Some(None),
                    BorderStyleKw::NotAStyle => {
                        match color::parse_color_with_scheme(tok, scheme_dark_of(style)) {
                            Some((c, m)) => {
                                color = Some(c);
                                color_modern = m;
                            }
                            None => return Some(false),
                        }
                    }
                }
            }
            let side_idx: Option<usize> = match name {
                "border-top" => Some(0),
                "border-right" => Some(1),
                "border-bottom" => Some(2),
                "border-left" => Some(3),
                _ => None,
            };
            if let Some(idx) = side_idx {
                if let Some(l) = width {
                    match idx {
                        0 => style.border_width.top = Some(l),
                        1 => style.border_width.right = Some(l),
                        2 => style.border_width.bottom = Some(l),
                        _ => style.border_width.left = Some(l),
                    }
                }
                if line.is_some() || color.is_some() {
                    let bs_box = style.ensure_border_sides();
                    if let Some(ls) = line {
                        bs_box.styles[idx] = ls;
                    }
                    if let Some(c) = color {
                        bs_box.colors[idx] = Some(c);
                        bs_box.colors_modern[idx] = color_modern;
                    }
                    if let Some(Some(bs)) = line {
                        if style.border_style.is_none() {
                            style.border_style = Some(bs);
                        }
                    }
                    if let Some(c) = color {
                        if style.border_color.is_none() {
                            style.border_color = Some(c);
                            style.border_color_modern = color_modern;
                        }
                    }
                }
            } else {
                // Uniform `border`: resets per-side overrides across all 4 sides.
                style.border_sides = None;
                if let Some(l) = width {
                    style.border_width = Sides {
                        top: Some(l),
                        right: Some(l),
                        bottom: Some(l),
                        left: Some(l),
                    };
                }
                match line {
                    Some(Some(bs)) => style.border_style = Some(bs),
                    Some(None) => style.border_style = None,
                    None => {}
                }
                if let Some(c) = color {
                    style.border_color = Some(c);
                    style.border_color_modern = color_modern;
                }
            }
            let applied = width.is_some() || line.is_some() || color.is_some();
            if applied {
                style.ua_chrome_flags |= 2;
            }
            applied
        }
        "border-top-width" | "border-right-width" | "border-bottom-width" | "border-left-width" => {
            let l = match v {
                "thin" => Some(Length::Px(1.0)),
                "medium" => Some(Length::Px(3.0)),
                "thick" => Some(Length::Px(5.0)),
                _ => len(v),
            };
            let Some(l) = l else { return Some(false) };
            match name {
                "border-top-width" => style.border_width.top = Some(l),
                "border-right-width" => style.border_width.right = Some(l),
                "border-bottom-width" => style.border_width.bottom = Some(l),
                _ => style.border_width.left = Some(l),
            }
            style.ua_chrome_flags |= 2;
            true
        }
        "border-top-style" | "border-right-style" | "border-bottom-style" | "border-left-style" => {
            let st = match border_style_kw(v) {
                BorderStyleKw::Line(bs) => Some(bs),
                BorderStyleKw::NoBorder => None,
                BorderStyleKw::NotAStyle => return Some(false),
            };
            let idx = match name {
                "border-top-style" => 0,
                "border-right-style" => 1,
                "border-bottom-style" => 2,
                _ => 3,
            };
            style.ensure_border_sides().styles[idx] = st;
            if let Some(bs) = st {
                if style.border_style.is_none() {
                    style.border_style = Some(bs);
                }
            }
            style.ua_chrome_flags |= 2;
            true
        }
        "border-top-color" | "border-right-color" | "border-bottom-color" | "border-left-color" => {
            let Some((c, m)) = color::parse_color_with_scheme(v, scheme_dark_of(style)) else {
                return Some(false);
            };
            let idx = match name {
                "border-top-color" => 0,
                "border-right-color" => 1,
                "border-bottom-color" => 2,
                _ => 3,
            };
            let bs_box = style.ensure_border_sides();
            bs_box.colors[idx] = Some(c);
            bs_box.colors_modern[idx] = m;
            true
        }
        "border-width" => {
            let sides = expand_sides(v, fonts);
            style.border_width = sides;
            let applied = sides.top.is_some();
            if applied {
                style.ua_chrome_flags |= 2;
            }
            applied
        }
        "border-style" => {
            let toks = split_sides(v);
            if toks.is_empty() || toks.len() > 4 {
                return Some(false);
            }
            let mut vals: Vec<Option<BorderStyle>> = Vec::with_capacity(toks.len());
            for tok in toks {
                match border_style_kw(tok) {
                    BorderStyleKw::Line(bs) => vals.push(Some(bs)),
                    BorderStyleKw::NoBorder => vals.push(None),
                    BorderStyleKw::NotAStyle => return Some(false),
                }
            }
            if vals.len() == 1 {
                style.border_style = vals[0];
                if let Some(bs) = style.border_sides.as_mut() {
                    bs.styles = [vals[0]; 4];
                }
            } else {
                let s4 = match vals.as_slice() {
                    [t, r] => [*t, *r, *t, *r],
                    [t, r, b] => [*t, *r, *b, *r],
                    [t, r, b, l] => [*t, *r, *b, *l],
                    _ => unreachable!(),
                };
                style.border_style = s4.iter().copied().find_map(|x| x);
                style.ensure_border_sides().styles = s4;
            }
            style.ua_chrome_flags |= 2;
            true
        }
        "border-color" => {
            let toks = split_sides(v);
            if toks.is_empty() || toks.len() > 4 {
                return Some(false);
            }
            let dark = scheme_dark_of(style);
            let mut vals: Vec<(Color, Option<ModernColor>)> = Vec::with_capacity(toks.len());
            for tok in toks {
                let Some(pair) = color::parse_color_with_scheme(tok, dark) else {
                    return Some(false);
                };
                vals.push(pair);
            }
            if vals.len() == 1 {
                style.border_color = Some(vals[0].0);
                style.border_color_modern = vals[0].1;
                if let Some(bs) = style.border_sides.as_mut() {
                    bs.colors = [Some(vals[0].0); 4];
                    bs.colors_modern = [vals[0].1; 4];
                }
            } else {
                let c4 = match vals.as_slice() {
                    [t, r] => [*t, *r, *t, *r],
                    [t, r, b] => [*t, *r, *b, *r],
                    [t, r, b, l] => [*t, *r, *b, *l],
                    _ => unreachable!(),
                };
                let bs_box = style.ensure_border_sides();
                for i in 0..4 {
                    bs_box.colors[i] = Some(c4[i].0);
                    bs_box.colors_modern[i] = c4[i].1;
                }
            }
            true
        }
        _ => return None,
    })
}
