//! Native WebIDL `FontFace` & CSS Fonts validation (Phase C3b).

use super::convert::{dom_string, fail, illegal_invocation, throw_dom_exception};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::fontfaceset_api::{
    cb_doc_fonts_get, cb_ffs_add, cb_ffs_check, cb_ffs_clear, cb_ffs_delete, cb_ffs_entries,
    cb_ffs_foreach, cb_ffs_handler_get, cb_ffs_handler_set, cb_ffs_has, cb_ffs_illegal_ctor,
    cb_ffs_keys, cb_ffs_load, cb_ffs_load_return_hit, cb_ffs_ready_get, cb_ffs_size_get,
    cb_ffs_status_get, cb_ffs_values, install_fontfaceset,
};
use super::value_families::{
    build_iface, define_method_on, object_create, require_args, require_new, seal_iface,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

pub(crate) fn fontface_external_refs() -> [RawCb; 22] {
    [
        cb_ff_ctor,
        cb_ff_family_get,
        cb_ff_family_set,
        cb_ff_desc_get,
        cb_ff_desc_set,
        cb_ff_status_get,
        cb_ff_loaded_get,
        cb_ff_load,
        cb_ffs_illegal_ctor,
        cb_ffs_handler_get,
        cb_ffs_handler_set,
        cb_ffs_ready_get,
        cb_ffs_status_get,
        cb_ffs_size_get,
        cb_ffs_check,
        cb_ffs_load,
        cb_ffs_load_return_hit,
        cb_ffs_add,
        cb_ffs_clear,
        cb_ffs_delete,
        cb_ffs_entries,
        cb_ffs_foreach,
    ]
}

pub(crate) fn fontface_extra_external_refs() -> [RawCb; 4] {
    [cb_ffs_has, cb_ffs_keys, cb_ffs_values, cb_doc_fonts_get]
}

// ---------------------------------------------------------------------------
// Pure Rust CSS Fonts descriptor & shorthand validators
// ---------------------------------------------------------------------------

const NAMED_STRETCH: &[&str] = &[
    "ultra-condensed",
    "extra-condensed",
    "condensed",
    "semi-condensed",
    "normal",
    "semi-expanded",
    "expanded",
    "extra-expanded",
    "ultra-expanded",
];

fn is_unsigned_decimal(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() {
        return false;
    }
    let mut i = 0;
    let mut has_digit = false;
    while i < b.len() && b[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
        if !has_digit || (frac_start == 1 && i == frac_start) {
            return false;
        }
    }
    has_digit && i == b.len()
}

fn is_pct(s: &str) -> bool {
    s.strip_suffix('%').is_some_and(is_unsigned_decimal)
}

fn validate_ff_desc(slot: &str, raw: &str) -> Option<String> {
    let t = raw.trim();
    match slot {
        "style" => {
            if t.eq_ignore_ascii_case("normal") || t.eq_ignore_ascii_case("italic") {
                return Some(t.to_string());
            }
            if t.get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("oblique"))
            {
                let rest = &t[7..];
                if rest.is_empty() {
                    return Some(t.to_string());
                }
                if rest.starts_with(char::is_whitespace) {
                    let deg = rest.trim_start();
                    if let Some(num) = deg
                        .strip_suffix("deg")
                        .or_else(|| deg.strip_suffix("DEG"))
                        .or_else(|| {
                            let cut = deg.len().checked_sub(3)?;
                            if deg
                                .get(cut..)
                                .is_some_and(|p| p.eq_ignore_ascii_case("deg"))
                            {
                                deg.get(..cut)
                            } else {
                                None
                            }
                        })
                    {
                        let n = num.strip_prefix('-').unwrap_or(num);
                        if !n.is_empty() && n.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
                            let mut parts = n.split('.');
                            let p1 = parts.next().unwrap_or("");
                            let p2 = parts.next();
                            if parts.next().is_none()
                                && !p1.is_empty()
                                && p1.bytes().all(|b| b.is_ascii_digit())
                                && p2.is_none_or(|x| x.bytes().all(|b| b.is_ascii_digit()))
                            {
                                return Some(t.to_string());
                            }
                        }
                    }
                }
            }
            None
        }
        "weight" => {
            if matches!(
                t.to_ascii_lowercase().as_str(),
                "normal" | "bold" | "bolder" | "lighter"
            ) {
                return Some(t.to_string());
            }
            let mut parts = t.split('.');
            let p1 = parts.next().unwrap_or("");
            let p2 = parts.next();
            if parts.next().is_none()
                && !p1.is_empty()
                && p1.bytes().all(|b| b.is_ascii_digit())
                && p2.is_none_or(|x| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit()))
            {
                if let Ok(n) = t.parse::<f64>() {
                    if (1.0..=1000.0).contains(&n) {
                        return Some(t.to_string());
                    }
                }
            }
            None
        }
        "stretch" => {
            let low = t.to_ascii_lowercase();
            if NAMED_STRETCH.contains(&low.as_str()) || is_pct(t) {
                Some(t.to_string())
            } else {
                None
            }
        }
        "display" => {
            if matches!(
                t.to_ascii_lowercase().as_str(),
                "auto" | "block" | "swap" | "fallback" | "optional"
            ) {
                Some(t.to_string())
            } else {
                None
            }
        }
        "unicodeRange" => {
            let mut out = Vec::new();
            for part in raw.split(',') {
                let p = part.trim();
                let rest = if p.get(..2).is_some_and(|q| q.eq_ignore_ascii_case("u+")) {
                    &p[2..]
                } else {
                    return None;
                };
                let (lo, hi) = match rest.split_once('-') {
                    Some((a, b)) => (a, Some(b)),
                    None => (rest, None),
                };
                if lo.is_empty()
                    || lo.len() > 6
                    || !lo.bytes().all(|b| b.is_ascii_hexdigit() || b == b'?')
                {
                    return None;
                }
                let norm = |s: &str| {
                    let trimmed = s.trim_start_matches('0');
                    let s2 = if trimmed.is_empty() { "0" } else { trimmed };
                    s2.to_ascii_uppercase()
                };
                if let Some(h) = hi {
                    if h.is_empty() || h.len() > 6 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return None;
                    }
                    out.push(format!("U+{}-{}", norm(lo), norm(h)));
                } else {
                    out.push(format!("U+{}", norm(lo)));
                }
            }
            Some(out.join(", "))
        }
        "variant" | "featureSettings" | "variationSettings" => {
            if !t.is_empty() {
                Some(t.to_string())
            } else {
                None
            }
        }
        "ascentOverride" | "descentOverride" | "lineGapOverride" => {
            if t.eq_ignore_ascii_case("normal") || is_pct(t) {
                Some(t.to_string())
            } else {
                None
            }
        }
        "sizeAdjust" => {
            if is_pct(t) {
                Some(t.to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

fn source_str_ok(src: &str) -> bool {
    let mut toks = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for ch in src.chars() {
        if let Some(q) = quote {
            cur.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            cur.push(ch);
            continue;
        }
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
        }
        if ch == ',' && depth == 0 {
            toks.push(cur.trim().to_string());
            cur.clear();
            continue;
        }
        cur.push(ch);
    }
    toks.push(cur.trim().to_string());
    if depth != 0 || toks.is_empty() {
        return false;
    }
    toks.iter().all(|t| {
        let low = t.to_ascii_lowercase();
        let after_fn = if let Some(r) = low.strip_prefix("url(") {
            r
        } else if let Some(r) = low.strip_prefix("local(") {
            r
        } else {
            return false;
        };
        let Some(close) = after_fn.find(')') else {
            return false;
        };
        let mut tail = after_fn[close + 1..].trim_start();
        if let Some(r) = tail.strip_prefix("format(") {
            let Some(c2) = r.find(')') else { return false };
            tail = r[c2 + 1..].trim_start();
        }
        if let Some(r) = tail.strip_prefix("tech(") {
            let Some(c3) = r.find(')') else { return false };
            tail = r[c3 + 1..].trim_start();
        }
        tail.is_empty()
    })
}

fn tokenize_font_shorthand(s: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in s.chars() {
        if let Some(q) = quote {
            cur.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            cur.push(ch);
            continue;
        }
        if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        cur.push(ch);
    }
    if quote.is_some() {
        return None;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    Some(out)
}

fn is_style_kw(tok: &str) -> bool {
    let low = tok.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "normal"
            | "italic"
            | "oblique"
            | "small-caps"
            | "bold"
            | "bolder"
            | "lighter"
            | "ultra-condensed"
            | "extra-condensed"
            | "condensed"
            | "semi-condensed"
            | "semi-expanded"
            | "expanded"
            | "extra-expanded"
            | "ultra-expanded"
    ) {
        return true;
    }
    let b = low.as_bytes();
    b.len() == 3 && (b'1'..=b'9').contains(&b[0]) && b[1] == b'0' && b[2] == b'0'
}

fn is_size_tok(tok: &str) -> bool {
    let low = tok.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "xx-small"
            | "x-small"
            | "small"
            | "medium"
            | "large"
            | "x-large"
            | "xx-large"
            | "xxx-large"
            | "smaller"
            | "larger"
    ) {
        return true;
    }
    let s = low.strip_prefix('+').unwrap_or(&low);
    const UNITS: &[&str] = &[
        "px", "em", "rem", "%", "pt", "pc", "cm", "mm", "in", "q", "ex", "ch", "vw", "vh", "vmin",
        "vmax",
    ];
    for &u in UNITS {
        if let Some(num) = s.strip_suffix(u) {
            if is_unsigned_decimal(num) {
                return true;
            }
        }
    }
    false
}

pub(super) fn parse_font_families(font: &str) -> Option<Vec<String>> {
    let toks = tokenize_font_shorthand(font.trim())?;
    if toks.is_empty() {
        return None;
    }
    let mut i = 0;
    while i < toks.len() && is_style_kw(&toks[i]) {
        i += 1;
    }
    if i >= toks.len() {
        return None;
    }
    let size = toks[i].split('/').next().unwrap_or("");
    if !is_size_tok(size) {
        return None;
    }
    i += 1;
    if i < toks.len() && toks[i].starts_with('/') {
        i += 1;
    }
    if i >= toks.len() {
        return None;
    }
    let fam_text = toks[i..].join(" ");
    let fams: Vec<String> = fam_text
        .split(',')
        .map(|f| strip_outer_quotes(f.trim()).to_string())
        .filter(|f| !f.is_empty())
        .collect();
    if fams.is_empty() {
        None
    } else {
        Some(fams)
    }
}

pub(super) fn strip_outer_quotes(s: &str) -> &str {
    let s = s
        .strip_prefix('"')
        .or_else(|| s.strip_prefix('\''))
        .unwrap_or(s);
    s.strip_suffix('"')
        .or_else(|| s.strip_suffix('\''))
        .unwrap_or(s)
}

// ---------------------------------------------------------------------------
// FontFace
// ---------------------------------------------------------------------------

const FF_DEFAULTS: &[(&str, &str)] = &[
    ("style", "normal"),
    ("weight", "normal"),
    ("stretch", "normal"),
    ("unicodeRange", "U+0-10FFFF"),
    ("variant", "normal"),
    ("featureSettings", "normal"),
    ("display", "auto"),
    ("ascentOverride", "normal"),
    ("descentOverride", "normal"),
    ("lineGapOverride", "normal"),
    ("sizeAdjust", "100%"),
    ("variationSettings", "normal"),
];

// Accessor prop name -> descriptor storage key (width aliases stretch).
const FF_DESC_PROPS: &[(&str, &str)] = &[
    ("style", "style"),
    ("weight", "weight"),
    ("width", "stretch"),
    ("stretch", "stretch"),
    ("unicodeRange", "unicodeRange"),
    ("variant", "variant"),
    ("featureSettings", "featureSettings"),
    ("display", "display"),
    ("ascentOverride", "ascentOverride"),
    ("descentOverride", "descentOverride"),
    ("lineGapOverride", "lineGapOverride"),
    ("sizeAdjust", "sizeAdjust"),
    ("variationSettings", "variationSettings"),
];

unsafe extern "C" fn cb_ff_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    const PRE: &str = "Failed to construct 'FontFace'";
    if !require_new(scope, &args, PRE) || !require_args(scope, args.length(), 2, PRE) {
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(fam) = dom_string(scope, args.get(0), PRE) else {
        return;
    };
    let src_v = args.get(1);
    let mut ok = if src_v.is_string() {
        source_str_ok(&src_v.to_rust_string_lossy(scope))
    } else if src_v.is_array_buffer() || src_v.is_array_buffer_view() {
        true
    } else {
        let Some(s) = src_v.to_string(scope) else {
            return;
        };
        source_str_ok(&s.to_rust_string_lossy(scope))
    };

    let desc_arg = args.get(2);
    if !desc_arg.is_undefined()
        && !desc_arg.is_null()
        && (!desc_arg.is_object() || desc_arg.is_function())
    {
        fail(
            scope,
            "The provided value is not of type 'FontFaceDescriptors'.",
            Some(PRE),
        );
        return;
    }
    let desc_in = Local::<v8::Object>::try_from(desc_arg).ok();

    let desc_obj = v8::Object::new(scope);
    for &(k, def_v) in FF_DEFAULTS {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = desc_obj.set(
            scope,
            ks.into(),
            v8::String::new(scope, def_v).unwrap().into(),
        );
    }
    if let Some(d) = desc_in {
        for &(k, _) in FF_DEFAULTS {
            let ks = v8::String::new(scope, k).unwrap();
            let Some(v) = d.get(scope, ks.into()) else {
                return;
            };
            if v.is_undefined() {
                continue;
            }
            let Some(s) = v.to_string(scope) else {
                return;
            };
            match validate_ff_desc(k, &s.to_rust_string_lossy(scope)) {
                Some(canon) => {
                    let _ = desc_obj.set(
                        scope,
                        ks.into(),
                        v8::String::new(scope, &canon).unwrap().into(),
                    );
                }
                None => ok = false,
            }
        }
        // `width` (CSS Fonts 4) lands after `stretch` in lexicographic order and wins.
        let wk = v8::String::new(scope, "width").unwrap();
        let Some(wv) = d.get(scope, wk.into()) else {
            return;
        };
        if !wv.is_undefined() {
            let Some(s) = wv.to_string(scope) else {
                return;
            };
            match validate_ff_desc("stretch", &s.to_rust_string_lossy(scope)) {
                Some(canon) => {
                    let sk = v8::String::new(scope, "stretch").unwrap();
                    let _ = desc_obj.set(
                        scope,
                        sk.into(),
                        v8::String::new(scope, &canon).unwrap().into(),
                    );
                }
                None => ok = false,
            }
        }
    }

    let global = scope.get_current_context().global(scope);
    let pk = v8::String::new(scope, "Promise").unwrap();
    let Some(p_ctor) = global
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(wr_v) = super::value_families::call_method(scope, p_ctor, "withResolvers", &[]) else {
        return;
    };
    let Ok(wr) = Local::<v8::Object>::try_from(wr_v) else {
        return;
    };
    let prk = v8::String::new(scope, "promise").unwrap();
    let rsk = v8::String::new(scope, "resolve").unwrap();
    let rjk = v8::String::new(scope, "reject").unwrap();
    let (Some(loaded_v), Some(resolve_v), Some(reject_v)) = (
        wr.get(scope, prk.into()),
        wr.get(scope, rsk.into()),
        wr.get(scope, rjk.into()),
    ) else {
        return;
    };
    if let Ok(p) = Local::<v8::Promise>::try_from(loaded_v) {
        p.mark_as_handled();
    }

    let status = if ok {
        "unloaded"
    } else {
        let err =
            super::convert::new_dom_exception(scope, "A network error occurred.", "NetworkError");
        if let Ok(rej_fn) = Local::<v8::Function>::try_from(reject_v) {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let _ = rej_fn.call(scope, undef, &[err]);
        }
        "error"
    };

    let st = v8::Object::new(scope);
    let pairs: [(&str, Local<v8::Value>); 6] = [
        ("family", v8::String::new(scope, &fam).unwrap().into()),
        ("desc", desc_obj.into()),
        ("status", v8::String::new(scope, status).unwrap().into()),
        ("loaded", loaded_v),
        ("resolve", resolve_v),
        ("loadP", v8::null(scope).into()),
    ];
    for (k, v) in pairs {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = st.set(scope, ks.into(), v);
    }

    let proto = Local::<v8::Object>::try_from(args.new_target())
        .ok()
        .and_then(|nt| {
            let pk = v8::String::new(scope, "prototype").unwrap();
            nt.get(scope, pk.into())
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let obj = match proto.and_then(|p| object_create(scope, p)) {
        Some(o) => o,
        None => args.this(),
    };
    wm_set(scope, wm, obj.into(), st.into());
    rv.set(obj.into());
}

unsafe extern "C" fn cb_ff_family_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(scope, "family").unwrap();
    if let Some(v) = st.get(scope, k.into()) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_ff_family_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(s) = dom_string(
        scope,
        args.get(0),
        "Failed to set the 'family' property on 'FontFace'",
    ) else {
        return;
    };
    let k = v8::String::new(scope, "family").unwrap();
    let _ = st.set(scope, k.into(), v8::String::new(scope, &s).unwrap().into());
}

unsafe extern "C" fn cb_ff_desc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let Some(&(_, slot)) = FF_DESC_PROPS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let dk = v8::String::new(scope, "desc").unwrap();
    let sk = v8::String::new(scope, slot).unwrap();
    if let Some(v) = st
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| d.get(scope, sk.into()))
    {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_ff_desc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let Some(&(prop, slot)) = FF_DESC_PROPS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let pre = format!("Failed to set the '{prop}' property on 'FontFace'");
    let Some(s) = dom_string(scope, args.get(0), &pre) else {
        return;
    };
    let Some(canon) = validate_ff_desc(slot, &s) else {
        throw_dom_exception(
            scope,
            &format!("{pre}: Failed to set '{s}' as a property value."),
            "SyntaxError",
        );
        return;
    };
    let dk = v8::String::new(scope, "desc").unwrap();
    let sk = v8::String::new(scope, slot).unwrap();
    if let Some(d) = st
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = d.set(
            scope,
            sk.into(),
            v8::String::new(scope, &canon).unwrap().into(),
        );
    }
}

unsafe extern "C" fn cb_ff_status_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(scope, "status").unwrap();
    if let Some(v) = st.get(scope, k.into()) {
        rv.set(v);
    }
}

pub(super) fn rejected_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    err: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let resolver = v8::PromiseResolver::new(scope)?;
    let _ = resolver.reject(scope, err);
    Some(resolver.get_promise(scope).into())
}

pub(super) fn rejected_illegal<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<Local<'s, v8::Value>> {
    let m = v8::String::new(scope, "Illegal invocation").unwrap();
    let e = v8::Exception::type_error(scope, m);
    rejected_promise(scope, e)
}

unsafe extern "C" fn cb_ff_loaded_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        if let Some(p) = rejected_illegal(scope) {
            rv.set(p);
        }
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        if let Some(p) = rejected_illegal(scope) {
            rv.set(p);
        }
        return;
    };
    let k = v8::String::new(scope, "loaded").unwrap();
    if let Some(v) = st.get(scope, k.into()) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_ff_load(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        if let Some(p) = rejected_illegal(scope) {
            rv.set(p);
        }
        return;
    };
    let this = args.this();
    let Some(st) =
        wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        if let Some(p) = rejected_illegal(scope) {
            rv.set(p);
        }
        return;
    };
    let lpk = v8::String::new(scope, "loadP").unwrap();
    let lp = st.get(scope, lpk.into());
    if lp.is_none_or(|v| v.is_null() || v.is_undefined()) {
        let sk = v8::String::new(scope, "status").unwrap();
        let status = st
            .get(scope, sk.into())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if status == "unloaded" {
            let _ = st.set(
                scope,
                sk.into(),
                v8::String::new(scope, "loaded").unwrap().into(),
            );
            let rk = v8::String::new(scope, "resolve").unwrap();
            if let Some(res_fn) = st
                .get(scope, rk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let _ = res_fn.call(scope, undef, &[this.into()]);
            }
        }
        let lk = v8::String::new(scope, "loaded").unwrap();
        if let Some(loaded) = st.get(scope, lk.into()) {
            let _ = st.set(scope, lpk.into(), loaded);
            rv.set(loaded);
        }
    } else if let Some(existing) = lp {
        rv.set(existing);
    }
}

pub fn install_fontface_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let (Some(face_wm), Some(state_wm), Some(insts_wm)) = (
        new_weak_map(scope, global),
        new_weak_map(scope, global),
        new_weak_map(scope, global),
    ) else {
        return;
    };

    // --- FontFace ---
    let face_slot = alloc_patch_slot(scope, global, face_wm.into());
    if let Some((ctor_obj, ffp)) =
        build_iface(scope, global, "FontFace", 2, cb_ff_ctor, Some(face_slot))
    {
        let fg = make_native_fn(scope, cb_ff_family_get, "get family", 0, Some(face_slot));
        let fs = make_native_fn(scope, cb_ff_family_set, "set family", 1, Some(face_slot));
        let fk: Local<Name> = v8::String::new(scope, "family").unwrap().into();
        define_accessor(scope, &h, ffp, fk, fg, fs, true, true);

        for (i, &(prop, _)) in FF_DESC_PROPS[..12].iter().enumerate() {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, face_wm.into());
            pair.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
            let slot = alloc_patch_slot(scope, global, pair.into());
            let g = make_native_fn(scope, cb_ff_desc_get, &format!("get {prop}"), 0, Some(slot));
            let s = make_native_fn(scope, cb_ff_desc_set, &format!("set {prop}"), 1, Some(slot));
            let pk: Local<Name> = v8::String::new(scope, prop).unwrap().into();
            define_accessor(scope, &h, ffp, pk, g, s, true, true);
        }
        if let Some(sg) = make_native_fn(scope, cb_ff_status_get, "get status", 0, Some(face_slot))
        {
            let sk: Local<Name> = v8::String::new(scope, "status").unwrap().into();
            define_accessor(scope, &h, ffp, sk, Some(sg), None, true, true);
        }
        if let Some(lg) = make_native_fn(scope, cb_ff_loaded_get, "get loaded", 0, Some(face_slot))
        {
            let lk: Local<Name> = v8::String::new(scope, "loaded").unwrap().into();
            define_accessor(scope, &h, ffp, lk, Some(lg), None, true, true);
        }
        define_method_on(scope, ffp, "load", 0, cb_ff_load, Some(face_slot));

        // variationSettings sits after load() in Chrome's own order
        let vpair = v8::Array::new(scope, 2);
        vpair.set_index(scope, 0, face_wm.into());
        vpair.set_index(scope, 1, v8::Integer::new(scope, 12).into());
        let vslot = alloc_patch_slot(scope, global, vpair.into());
        let vg = make_native_fn(
            scope,
            cb_ff_desc_get,
            "get variationSettings",
            0,
            Some(vslot),
        );
        let vs = make_native_fn(
            scope,
            cb_ff_desc_set,
            "set variationSettings",
            1,
            Some(vslot),
        );
        let vk: Local<Name> = v8::String::new(scope, "variationSettings").unwrap().into();
        define_accessor(scope, &h, ffp, vk, vg, vs, true, true);

        seal_iface(scope, ctor_obj, ffp);
    }

    install_fontfaceset(scope, global, &h, face_wm, state_wm, insts_wm);
}
