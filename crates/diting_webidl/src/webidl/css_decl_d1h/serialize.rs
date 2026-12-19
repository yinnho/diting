//! CSSOM §6.7.2 CSS declaration block serialization (shorthand merging,
//! logical property group barrier checks, and `!important` priority flags).

use v8::Local;

use super::super::blob_form_d1e::v8_str;
use super::super::css_rules_keyframes_d1m::{
    is_css_wide_keyword, reconstruct_box_shorthand, shorthand_longhands,
};
use super::{helpers, own_string_entries};

pub(super) fn get_prio_flag(
    scope: &mut v8::PinScope<'_, '_>,
    priorities: Option<Local<'_, v8::Object>>,
    k: &str,
) -> bool {
    let Some(prios) = priorities else {
        return false;
    };
    let kv = v8_str(scope, k);
    prios
        .get(scope, kv.into())
        .is_some_and(|pv| pv.is_string() && pv.to_rust_string_lossy(scope) == "important")
}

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

pub(super) fn serialize_css_props(
    scope: &mut v8::PinScope<'_, '_>,
    props: Local<'_, v8::Object>,
    priorities: Option<Local<'_, v8::Object>>,
) -> String {
    let entries = own_string_entries(scope, props);
    if entries.is_empty() {
        return String::new();
    }
    let map: std::collections::HashMap<&str, &str> = entries
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let merge_overflow = map.contains_key("overflow-x")
        && map.contains_key("overflow-y")
        && get_prio_flag(scope, priorities, "overflow-x")
            == get_prio_flag(scope, priorities, "overflow-y");
    let merge_bg_pos = map.contains_key("background-position-x")
        && map.contains_key("background-position-y")
        && get_prio_flag(scope, priorities, "background-position-x")
            == get_prio_flag(scope, priorities, "background-position-y")
        && {
            let x = map["background-position-x"];
            let y = map["background-position-y"];
            (x == y && is_css_wide_keyword(x))
                || (!is_css_wide_keyword(x) && !is_css_wide_keyword(y))
        };
    let merge_flex = map.contains_key("flex-grow")
        && map.contains_key("flex-shrink")
        && map.contains_key("flex-basis")
        && get_prio_flag(scope, priorities, "flex-grow")
            == get_prio_flag(scope, priorities, "flex-shrink")
        && get_prio_flag(scope, priorities, "flex-grow")
            == get_prio_flag(scope, priorities, "flex-basis")
        && {
            let (g, s, b) = (map["flex-grow"], map["flex-shrink"], map["flex-basis"]);
            let any_wide =
                is_css_wide_keyword(g) || is_css_wide_keyword(s) || is_css_wide_keyword(b);
            !any_wide || (g == s && s == b)
        };

    let mut emitted_overflow = false;
    let mut emitted_flex = false;
    let mut emitted_bg_pos = false;
    const BOX_SHORTHANDS: &[&str] = &[
        "padding",
        "padding-inline",
        "padding-block",
        "margin",
        "margin-inline",
        "margin-block",
        "inset",
        "inset-inline",
        "inset-block",
        "gap",
        "border-width",
        "border-style",
        "border-color",
    ];
    let mut box_merge: [bool; 13] = [false; 13];
    let mut box_emitted: [bool; 13] = [false; 13];
    for (bi, &sh) in BOX_SHORTHANDS.iter().enumerate() {
        if let Some(lhs) = shorthand_longhands(sh) {
            if lhs.iter().all(|lh| map.contains_key(lh)) {
                let p0 = get_prio_flag(scope, priorities, lhs[0]);
                let prios_ok = lhs[1..]
                    .iter()
                    .all(|lh| get_prio_flag(scope, priorities, lh) == p0);
                let any_wide = lhs.iter().any(|lh| is_css_wide_keyword(map[lh]));
                let wide_ok = !any_wide || lhs.iter().all(|lh| map[lh] == map[lhs[0]]);
                // CSSOM §6.7.2: shorthands cannot merge if another property in
                // the same logical property group appears between its longhands.
                let group_ok = match helpers::logical_prop_group(lhs[0]) {
                    Some((gid, _)) => {
                        let mut lo = usize::MAX;
                        let mut hi = 0usize;
                        for (idx, (ek, _)) in entries.iter().enumerate() {
                            if lhs.contains(&ek.as_str()) {
                                lo = lo.min(idx);
                                hi = hi.max(idx);
                            }
                        }
                        !(lo..=hi).any(|idx| {
                            let ek = entries[idx].0.as_str();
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
    for (k, v) in &entries {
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
                        let vals: Vec<&str> = lhs.iter().map(|lh| map[lh]).collect();
                        let sh_val = reconstruct_box_shorthand(&vals);
                        if count > 0 {
                            out.push_str("; ");
                        }
                        count += 1;
                        out.push_str(sh);
                        out.push_str(": ");
                        out.push_str(&sh_val);
                        if get_prio_flag(scope, priorities, lhs[0]) {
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
            let ox = map["overflow-x"];
            let oy = map["overflow-y"];
            let sh = if ox == oy {
                ox.to_string()
            } else {
                format!("{ox} {oy}")
            };
            if count > 0 {
                out.push_str("; ");
            }
            count += 1;
            out.push_str("overflow: ");
            out.push_str(&sh);
            if get_prio_flag(scope, priorities, "overflow-x") {
                out.push_str(" !important");
            }
            continue;
        }
        if merge_bg_pos && (k == "background-position-x" || k == "background-position-y") {
            if emitted_bg_pos {
                continue;
            }
            emitted_bg_pos = true;
            let sh = join_bg_pos_layers(map["background-position-x"], map["background-position-y"]);
            if count > 0 {
                out.push_str("; ");
            }
            count += 1;
            out.push_str("background-position: ");
            out.push_str(&sh);
            if get_prio_flag(scope, priorities, "background-position-x") {
                out.push_str(" !important");
            }
            continue;
        }
        if merge_flex && matches!(k.as_str(), "flex-grow" | "flex-shrink" | "flex-basis") {
            if emitted_flex {
                continue;
            }
            emitted_flex = true;
            let g = map["flex-grow"];
            let s = map["flex-shrink"];
            let b = map["flex-basis"];
            let sh = if g == s && s == b && is_css_wide_keyword(g) {
                g.to_string()
            } else {
                format!("{g} {s} {b}")
            };
            if count > 0 {
                out.push_str("; ");
            }
            count += 1;
            out.push_str("flex: ");
            out.push_str(&sh);
            if get_prio_flag(scope, priorities, "flex-grow") {
                out.push_str(" !important");
            }
            continue;
        }
        if count > 0 {
            out.push_str("; ");
        }
        count += 1;
        out.push_str(k);
        out.push_str(": ");
        out.push_str(v);
        if get_prio_flag(scope, priorities, k) {
            out.push_str(" !important");
        }
    }
    if count > 0 {
        out.push(';');
    }
    out
}
