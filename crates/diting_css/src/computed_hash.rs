//! Layout-only hashing helpers used by [`crate::computed::ComputedStyle::hash_layout_fields`].

use std::hash::{Hash, Hasher};

use crate::content::ContentValue;
use crate::geom::{Length, LineHeightSpec, Sides};
use crate::style_kw::{FontStyle, GridTrack, MathNode, TrackSize, VerticalAlign};

#[inline]
pub(crate) fn hash_f32<H: Hasher>(v: f32, h: &mut H) {
    let bits = if v == 0.0 {
        0.0f32.to_bits()
    } else if v.is_nan() {
        f32::NAN.to_bits()
    } else {
        v.to_bits()
    };
    bits.hash(h);
}

#[inline]
pub(crate) fn hash_opt_f32<H: Hasher>(v: Option<f32>, h: &mut H) {
    match v {
        None => 0u8.hash(h),
        Some(x) => {
            1u8.hash(h);
            hash_f32(x, h);
        }
    }
}

#[inline]
pub(crate) fn hash_opt_disc<T, H: Hasher>(v: &Option<T>, h: &mut H) {
    match v {
        None => 0u8.hash(h),
        Some(x) => {
            1u8.hash(h);
            std::mem::discriminant(x).hash(h);
        }
    }
}

#[inline]
pub(crate) fn hash_length<H: Hasher>(l: Length, h: &mut H) {
    match l {
        Length::Px(v) => {
            0u8.hash(h);
            hash_f32(v, h);
        }
        Length::Percent(v) => {
            1u8.hash(h);
            hash_f32(v, h);
        }
        Length::Calc { percent, px } => {
            2u8.hash(h);
            hash_f32(percent, h);
            hash_f32(px, h);
        }
        Length::Auto => 3u8.hash(h),
        Length::MinContent => 4u8.hash(h),
        Length::MaxContent => 5u8.hash(h),
        Length::FitContent => 6u8.hash(h),
    }
}

#[inline]
pub(crate) fn hash_opt_length<H: Hasher>(v: Option<Length>, h: &mut H) {
    match v {
        None => 0u8.hash(h),
        Some(l) => {
            1u8.hash(h);
            hash_length(l, h);
        }
    }
}

#[inline]
pub(crate) fn hash_sides<H: Hasher>(s: Sides, h: &mut H) {
    hash_opt_length(s.top, h);
    hash_opt_length(s.right, h);
    hash_opt_length(s.bottom, h);
    hash_opt_length(s.left, h);
}

pub(crate) fn hash_opt_font_style<H: Hasher>(v: Option<FontStyle>, h: &mut H) {
    match v {
        None => 0u8.hash(h),
        Some(FontStyle::Normal) => 1u8.hash(h),
        Some(FontStyle::Italic) => 2u8.hash(h),
        Some(FontStyle::Oblique(deg)) => {
            3u8.hash(h);
            hash_f32(deg, h);
        }
    }
}

pub(crate) fn hash_opt_line_height<H: Hasher>(v: Option<LineHeightSpec>, h: &mut H) {
    match v {
        None => 0u8.hash(h),
        Some(LineHeightSpec::Normal) => 1u8.hash(h),
        Some(LineHeightSpec::Number(n)) => {
            2u8.hash(h);
            hash_f32(n, h);
        }
        Some(LineHeightSpec::Px(px)) => {
            3u8.hash(h);
            hash_f32(px, h);
        }
    }
}

pub(crate) fn hash_opt_vertical_align<H: Hasher>(v: Option<VerticalAlign>, h: &mut H) {
    match v {
        None => 0u8.hash(h),
        Some(VerticalAlign::Top) => 1u8.hash(h),
        Some(VerticalAlign::Middle) => 2u8.hash(h),
        Some(VerticalAlign::Bottom) => 3u8.hash(h),
        Some(VerticalAlign::Baseline) => 4u8.hash(h),
        Some(VerticalAlign::Sub) => 5u8.hash(h),
        Some(VerticalAlign::Super) => 6u8.hash(h),
        Some(VerticalAlign::Length(px)) => {
            7u8.hash(h);
            hash_f32(px, h);
        }
        Some(VerticalAlign::Percent(p)) => {
            8u8.hash(h);
            hash_f32(p, h);
        }
    }
}

fn hash_math_node<H: Hasher>(n: &MathNode, h: &mut H) {
    n.op.hash(h);
    n.n.hash(h);
    n.kids.hash(h);
    hash_f32(n.percent, h);
    hash_f32(n.px, h);
}

fn hash_track_size<H: Hasher>(t: &TrackSize, h: &mut H) {
    match t {
        TrackSize::Fr(v) => {
            0u8.hash(h);
            hash_f32(*v, h);
        }
        TrackSize::Px(v) => {
            1u8.hash(h);
            hash_f32(*v, h);
        }
        TrackSize::Percent(v) => {
            2u8.hash(h);
            hash_f32(*v, h);
        }
        TrackSize::Calc { percent, px } => {
            3u8.hash(h);
            hash_f32(*percent, h);
            hash_f32(*px, h);
        }
        TrackSize::Math { root, nodes } => {
            4u8.hash(h);
            root.hash(h);
            for n in nodes {
                hash_math_node(n, h);
            }
        }
        TrackSize::Auto => 5u8.hash(h),
    }
}

pub(crate) fn hash_grid_tracks<H: Hasher>(v: Option<&Vec<GridTrack>>, h: &mut H) {
    match v {
        None => 0u8.hash(h),
        Some(tracks) => {
            1u8.hash(h);
            tracks.len().hash(h);
            for t in tracks {
                match t {
                    GridTrack::Fr(x) => {
                        0u8.hash(h);
                        hash_f32(*x, h);
                    }
                    GridTrack::Px(x) => {
                        1u8.hash(h);
                        hash_f32(*x, h);
                    }
                    GridTrack::Percent(x) => {
                        2u8.hash(h);
                        hash_f32(*x, h);
                    }
                    GridTrack::Calc { percent, px } => {
                        3u8.hash(h);
                        hash_f32(*percent, h);
                        hash_f32(*px, h);
                    }
                    GridTrack::Math { root, nodes } => {
                        4u8.hash(h);
                        root.hash(h);
                        for n in nodes {
                            hash_math_node(n, h);
                        }
                    }
                    GridTrack::FitContent { percent, px } => {
                        5u8.hash(h);
                        hash_f32(*percent, h);
                        hash_f32(*px, h);
                    }
                    GridTrack::Auto => 6u8.hash(h),
                    GridTrack::MinMax { min, max } => {
                        7u8.hash(h);
                        hash_track_size(min, h);
                        hash_track_size(max, h);
                    }
                }
            }
        }
    }
}

pub(crate) fn hash_content_value<H: Hasher>(cv: &ContentValue, h: &mut H) {
    match cv {
        ContentValue::Str(s) => {
            0u8.hash(h);
            s.hash(h);
        }
        ContentValue::Attr(a) => {
            1u8.hash(h);
            a.hash(h);
        }
        ContentValue::Counter { name, style } => {
            2u8.hash(h);
            name.hash(h);
            std::mem::discriminant(style).hash(h);
        }
        ContentValue::Counters { name, sep, style } => {
            3u8.hash(h);
            name.hash(h);
            sep.hash(h);
            std::mem::discriminant(style).hash(h);
        }
        ContentValue::OpenQuote => 4u8.hash(h),
        ContentValue::CloseQuote => 5u8.hash(h),
        ContentValue::NoQuote { close } => {
            6u8.hash(h);
            close.hash(h);
        }
        ContentValue::List(items) => {
            7u8.hash(h);
            items.len().hash(h);
            for item in items {
                hash_content_value(item, h);
            }
        }
    }
}
