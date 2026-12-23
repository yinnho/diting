//! CSSOM §6.7.2 CSS declaration block serialization (shorthand merging,
//! logical property group barrier checks, and `!important` priority flags).
//!
//! Pure Rust — zero V8 FFI crossings (operates directly on `CssDeclState::entries`).

use std::collections::HashMap;

use super::helpers;
use crate::webidl::cssom::css_rules_keyframes::{
    is_css_wide_keyword, reconstruct_box_shorthand, shorthand_longhands,
};

pub(super) fn join_bg_pos_layers(xs: &str, ys: &str) -> String {
    if xs == ys && is_css_wide_keyword(xs) {
        return xs.to_string();
    }
    xs.split(',')
        .zip(ys.split(','))
        .map(|(x, y)| format!("{} {}", x.trim(), y.trim()))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn serialize_css_props(entries: &[(String, String, bool)]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    // Single-declaration fast path: no multi-longhand shorthand can merge.
    if entries.len() == 1 {
        let (k, v, imp) = &entries[0];
        let mut out = String::with_capacity(k.len() + v.len() + 16);
        if k.starts_with("--") {
            push_escaped_custom_ident(k, &mut out);
        } else {
            out.push_str(k);
        }
        out.push_str(": ");
        out.push_str(v);
        if *imp {
            out.push_str(" !important");
        }
        out.push(';');
        return out;
    }

    let all_entry = entries
        .iter()
        .enumerate()
        .find(|(_, (k, _, _))| k == "all")
        .map(|(idx, (_, v, imp))| (idx, v.as_str(), *imp));

    let effective_entries: Vec<&(String, String, bool)> = entries
        .iter()
        .enumerate()
        .filter(|&(entry_idx, (k, v, imp))| {
            if let Some((all_idx, all_v, all_imp)) = all_entry {
                if entry_idx > all_idx
                    && !super::is_all_excluded_prop(k)
                    && v == all_v
                    && *imp == all_imp
                {
                    return false;
                }
            }
            true
        })
        .map(|(_, e)| e)
        .collect();

    let map: HashMap<&str, (&str, bool)> = effective_entries
        .iter()
        .map(|(k, v, imp)| (k.as_str(), (v.as_str(), *imp)))
        .collect();

    let merge_overflow = match (map.get("overflow-x"), map.get("overflow-y")) {
        (Some(&(_, px)), Some(&(_, py))) => px == py,
        _ => false,
    };
    let merge_bg_pos = match (
        map.get("background-position-x"),
        map.get("background-position-y"),
    ) {
        (Some(&(x, px)), Some(&(y, py))) => {
            px == py
                && ((x == y && is_css_wide_keyword(x))
                    || (!is_css_wide_keyword(x) && !is_css_wide_keyword(y)))
        }
        _ => false,
    };
    let merge_flex = match (
        map.get("flex-grow"),
        map.get("flex-shrink"),
        map.get("flex-basis"),
    ) {
        (Some(&(g, pg)), Some(&(s, ps)), Some(&(b, pb))) => {
            pg == ps && pg == pb && {
                let any_wide =
                    is_css_wide_keyword(g) || is_css_wide_keyword(s) || is_css_wide_keyword(b);
                !any_wide || (g == s && s == b)
            }
        }
        _ => false,
    };

    let mut emitted_overflow = false;
    let mut emitted_flex = false;
    let mut emitted_bg_pos = false;
    #[rustfmt::skip]
    const BOX_SHORTHANDS: &[&str] = &[
        "padding", "padding-inline", "padding-block", "margin", "margin-inline", "margin-block",
        "inset", "inset-inline", "inset-block", "gap", "border-width", "border-style",
        "border-color",
    ];
    let mut box_merge: [bool; 13] = [false; 13];
    let mut box_emitted: [bool; 13] = [false; 13];
    for (bi, &sh) in BOX_SHORTHANDS.iter().enumerate() {
        if let Some(lhs) = shorthand_longhands(sh) {
            if lhs
                .iter()
                .all(|lh| map.get(lh).is_some_and(|(v, _)| !v.is_empty()))
            {
                let (v0, p0) = map[lhs[0]];
                let prios_ok = lhs[1..].iter().all(|lh| map[lh].1 == p0);
                let any_wide = lhs.iter().any(|lh| is_css_wide_keyword(map[lh].0));
                let wide_ok = !any_wide || lhs.iter().all(|lh| map[lh].0 == v0);
                // CSSOM §6.7.2: shorthands cannot merge if another property in
                // the same logical property group appears between its longhands.
                let group_ok = match helpers::logical_prop_group(lhs[0]) {
                    Some((gid, _)) => {
                        let mut lo = usize::MAX;
                        let mut hi = 0usize;
                        for (idx, (ek, _, _)) in effective_entries.iter().enumerate() {
                            if lhs.contains(&ek.as_str()) {
                                lo = lo.min(idx);
                                hi = hi.max(idx);
                            }
                        }
                        !(lo..=hi).any(|idx| {
                            let ek = effective_entries[idx].0.as_str();
                            !lhs.contains(&ek)
                                && helpers::logical_prop_group(ek).is_some_and(|(g, _)| g == gid)
                        })
                    }
                    None => true,
                };
                if prios_ok && wide_ok && group_ok {
                    box_merge[bi] = true;
                }
            }
        }
    }

    let mut out = String::new();
    let mut count = 0usize;
    for (k, v, imp) in effective_entries {
        let mut handled_box = false;
        for (bi, &sh) in BOX_SHORTHANDS.iter().enumerate() {
            if !box_merge[bi] {
                continue;
            }
            if let Some(lhs) = shorthand_longhands(sh) {
                if lhs.contains(&k.as_str()) {
                    handled_box = true;
                    if !box_emitted[bi] {
                        box_emitted[bi] = true;
                        let vals: Vec<&str> = lhs.iter().map(|lh| map[lh].0).collect();
                        let sh_val = reconstruct_box_shorthand(&vals);
                        if count > 0 {
                            out.push_str("; ");
                        }
                        count += 1;
                        out.push_str(sh);
                        out.push_str(": ");
                        out.push_str(&sh_val);
                        if map[lhs[0]].1 {
                            out.push_str(" !important");
                        }
                    }
                    break;
                }
            }
        }
        if handled_box {
            continue;
        }
        if merge_overflow && (k == "overflow-x" || k == "overflow-y") {
            if emitted_overflow {
                continue;
            }
            emitted_overflow = true;
            let (ox, ox_imp) = map["overflow-x"];
            let (oy, _) = map["overflow-y"];
            if count > 0 {
                out.push_str("; ");
            }
            count += 1;
            out.push_str("overflow: ");
            out.push_str(ox);
            if ox != oy {
                out.push(' ');
                out.push_str(oy);
            }
            if ox_imp {
                out.push_str(" !important");
            }
            continue;
        }
        if merge_bg_pos && (k == "background-position-x" || k == "background-position-y") {
            if emitted_bg_pos {
                continue;
            }
            emitted_bg_pos = true;
            let (bx, bx_imp) = map["background-position-x"];
            let (by, _) = map["background-position-y"];
            let sh = join_bg_pos_layers(bx, by);
            if count > 0 {
                out.push_str("; ");
            }
            count += 1;
            out.push_str("background-position: ");
            out.push_str(&sh);
            if bx_imp {
                out.push_str(" !important");
            }
            continue;
        }
        if merge_flex && matches!(k.as_str(), "flex-grow" | "flex-shrink" | "flex-basis") {
            if emitted_flex {
                continue;
            }
            emitted_flex = true;
            let (g, g_imp) = map["flex-grow"];
            let (s, _) = map["flex-shrink"];
            let (b, _) = map["flex-basis"];
            if count > 0 {
                out.push_str("; ");
            }
            count += 1;
            out.push_str("flex: ");
            if g == s && s == b && is_css_wide_keyword(g) {
                out.push_str(g);
            } else {
                out.push_str(g);
                out.push(' ');
                out.push_str(s);
                out.push(' ');
                out.push_str(b);
            }
            if g_imp {
                out.push_str(" !important");
            }
            continue;
        }
        if count > 0 {
            out.push_str("; ");
        }
        count += 1;
        if k.starts_with("--") {
            push_escaped_custom_ident(k, &mut out);
        } else {
            out.push_str(k);
        }
        out.push_str(": ");
        out.push_str(v);
        if *imp {
            out.push_str(" !important");
        }
    }
    if count > 0 {
        out.push(';');
    }
    out
}

fn push_escaped_custom_ident(s: &str, out: &mut String) {
    use std::fmt::Write as _;
    for c in s.chars() {
        let code = c as u32;
        if code == 0 {
            out.push('\u{FFFD}');
        } else if (0x0001..=0x001F).contains(&code) || code == 0x007F {
            let _ = write!(out, "\\{code:x} ");
        } else if code >= 0x0080 || c == '-' || c == '_' || c.is_ascii_alphanumeric() {
            out.push(c);
        } else {
            out.push('\\');
            out.push(c);
        }
    }
}
