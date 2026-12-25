//! Constructable `adoptedStyleSheets` (`Document` & `ShadowRoot`).
//!
//! Split out of `cssom_sheets_d1h.rs` to keep both modules well below the
//! 1,500-line module cap.

use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, as_set, idx_arr, idx_i32, idx_obj, idx_u32, istr, priv_get_obj,
    priv_set, prop_arr, prop_bool, prop_fn, prop_i32, prop_map, prop_obj, prop_set, prop_str,
    prop_u32, set_prop_i32, set_prop_str, webidl_cb,
};
use std::collections::HashSet;
use v8::{self, Local};

use super::css_rules_parse::{contains_bare_host, parse_array_index, replace_bare_host};
use super::cssom_sheets::read_slot_obj;
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::dom::dom_wrap_sel::{def_acc_data, mk_fn};
use crate::webidl::fetch::blob_form::{
    call_global, call_method, collect_iterable, get_prop, set_prop, v8_str,
};
use crate::webidl::window::tail_dom_canvas::alloc_patch_slot;

fn adopted_cache_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:adopted_sheet_cache");
    v8::Private::for_api(scope, Some(k))
}

fn adopted_cache_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'_, v8::Object>,
    sheet: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let epoch = prop_i32(scope, state, "cacheEpoch").unwrap_or(0);
    let pk = adopted_cache_priv(scope);
    let pair = sheet.get_private(scope, pk).and_then(as_arr)?;
    if idx_i32(scope, pair, 0)? == epoch {
        idx_obj(scope, pair, 1)
    } else {
        None
    }
}

fn arr_set_data(
    scope: &mut v8::PinScope<'_, '_>,
    arr: Local<'_, v8::Array>,
    idx: u32,
    val: Local<'_, v8::Value>,
) {
    let k = v8_str(scope, &idx.to_string());
    let _ = arr.create_data_property(scope, k.into(), val);
}

fn adopted_cache_set(
    scope: &mut v8::PinScope<'_, '_>,
    state: Local<'_, v8::Object>,
    sheet: Local<'_, v8::Object>,
    info: Local<'_, v8::Object>,
) {
    let epoch = prop_i32(scope, state, "cacheEpoch").unwrap_or(0);
    let pair = v8::Array::new(scope, 2);
    arr_set_data(scope, pair, 0, v8::Integer::new(scope, epoch).into());
    arr_set_data(scope, pair, 1, info.into());
    let pk = adopted_cache_priv(scope);
    let _ = sheet.set_private(scope, pk, pair.into());
}

fn adopted_token_for_host_rules(
    scope: &mut v8::PinScope<'_, '_>,
    state: Local<'_, v8::Object>,
    host_key: &str,
) -> String {
    let Some(map) = prop_map(scope, state, "hostGroupTokens") else {
        return String::new();
    };
    let hk = v8_str(scope, host_key);
    if let Some(existing) = map
        .get(scope, hk.into())
        .filter(|v| v.is_string() && !v.to_rust_string_lossy(scope).is_empty())
    {
        return existing.to_rust_string_lossy(scope);
    }
    let next_seq = prop_i32(scope, state, "hostSeq").unwrap_or(0) + 1;
    set_prop_i32(scope, state, "hostSeq", next_seq);
    let tok = format!("s{next_seq}");
    let tv = v8_str(scope, &tok);
    let _ = map.set(scope, hk.into(), tv.into());
    tok
}

fn adopted_analyze_sheet<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'_, v8::Object>,
    sheet: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(hit) = adopted_cache_get(scope, state, sheet) {
        return hit;
    }
    let base_url_opt = prop_bool(scope, sheet, "_constructed")
        .then(|| prop_str(scope, sheet, "_baseURL").filter(|s| !s.is_empty()))
        .flatten();
    let global = scope.get_current_context().global(scope);
    let mut rule_texts: Vec<String> = Vec::new();
    let mut host_parts: Vec<String> = Vec::new();
    if let Some(rules) = prop_arr(scope, sheet, "_rules") {
        for i in 0..rules.length() {
            let Some(r) = idx_obj(scope, rules, i) else {
                continue;
            };
            let mut t = get_prop(scope, r, "cssText")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if t.is_empty() {
                continue;
            }
            if let Some(ref bu) = base_url_opt {
                t = crate::webidl::iframe::iframe_scripts::resolve_relative_urls_in_css(
                    scope, global, &t, bu,
                );
            }
            if contains_bare_host(&t) {
                host_parts.push(t.clone());
            }
            rule_texts.push(t);
        }
    }
    let token = if !host_parts.is_empty() {
        adopted_token_for_host_rules(scope, state, &host_parts.join("\n"))
    } else {
        String::new()
    };
    let scope_sel = if !token.is_empty() {
        format!("[data-diting-css-host~=\"{token}\"]")
    } else {
        String::new()
    };
    let doc_lines = v8::Array::new(scope, rule_texts.len() as i32);
    let mut host_only_lines: Vec<String> = Vec::new();
    let mut shadow_scoped_lines: Vec<String> = Vec::new();
    for (i, t) in rule_texts.iter().enumerate() {
        let dl = v8_str(scope, t);
        arr_set_data(scope, doc_lines, i as u32, dl.into());
        if contains_bare_host(t) {
            if !scope_sel.is_empty() {
                host_only_lines.push(replace_bare_host(t, &scope_sel));
            }
        } else {
            shadow_scoped_lines.push(t.clone());
        }
    }
    let shadow_host_arr = v8::Array::new(scope, host_only_lines.len() as i32);
    for (i, s) in host_only_lines.iter().enumerate() {
        let sv = v8_str(scope, s);
        arr_set_data(scope, shadow_host_arr, i as u32, sv.into());
    }
    let shadow_scoped_arr = v8::Array::new(scope, shadow_scoped_lines.len() as i32);
    for (i, s) in shadow_scoped_lines.iter().enumerate() {
        let sv = v8_str(scope, s);
        arr_set_data(scope, shadow_scoped_arr, i as u32, sv.into());
    }
    let shadow_scoped_text = if shadow_scoped_lines.is_empty() {
        String::new()
    } else {
        let mut s_seen: HashSet<&str> = HashSet::with_capacity(shadow_scoped_lines.len());
        let mut s_dedup: Vec<&str> = Vec::with_capacity(shadow_scoped_lines.len());
        for line in shadow_scoped_lines.iter().rev() {
            if s_seen.insert(line.as_str()) {
                s_dedup.push(line.as_str());
            }
        }
        s_dedup.reverse();
        format!("{}\n", s_dedup.join("\n"))
    };
    let info = v8::Object::new(scope);
    let tv = v8_str(scope, &token);
    let sst = v8_str(scope, &shadow_scoped_text);
    set_prop(scope, info, "token", tv.into());
    set_prop(scope, info, "docLines", doc_lines.into());
    set_prop(scope, info, "shadowHostLines", shadow_host_arr.into());
    set_prop(scope, info, "shadowScopedLines", shadow_scoped_arr.into());
    set_prop(scope, info, "shadowScopedText", sst.into());
    adopted_cache_set(scope, state, sheet, info);
    info
}

fn adopted_set_host_attr(
    scope: &mut v8::PinScope<'_, '_>,
    host: Local<'_, v8::Object>,
    tokens: &[String],
) {
    let next = tokens.join(" ");
    let cur = prop_str(scope, host, "_ditingCssHost").unwrap_or_default();
    if cur == next {
        return;
    }
    {
        v8::tc_scope!(let tc, scope);
        set_prop_str(tc, host, "_ditingCssHost", &next);
        if tc.has_caught() {
            tc.reset();
        }
    }
    {
        v8::tc_scope!(let tc, scope);
        let ak = v8_str(tc, "data-diting-css-host");
        if !next.is_empty() {
            let nv = v8_str(tc, &next);
            let _ = call_method(tc, host, "setAttribute", &[ak.into(), nv.into()]);
        } else {
            let _ = call_method(tc, host, "removeAttribute", &[ak.into()]);
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
}

fn adopted_iframe_root_nid(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
) -> Option<u32> {
    let root = prop_obj(scope, owner, "_root")?;
    if !prop_bool(scope, root, "_isIframeDocRoot") {
        return None;
    }
    crate::dom_wrapper::dom_node_nid(scope, root).and_then(|n| u32::try_from(n).ok())
}

fn adopted_sync_owner_iframe<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'s, v8::Object>,
    root_nid: u32,
    items: &[Local<'s, v8::Value>],
) {
    let mut lines: Vec<String> = Vec::new();
    for item in items {
        let Some(sh) = as_obj(*item) else {
            continue;
        };
        if prop_bool(scope, sh, "disabled") {
            continue;
        }
        let info = adopted_analyze_sheet(scope, state, sh);
        if let Some(doc_lines) = prop_arr(scope, info, "docLines") {
            for li in 0..doc_lines.length() {
                if let Some(lv) = doc_lines.get_index(scope, li) {
                    lines.push(lv.to_rust_string_lossy(scope));
                }
            }
        }
    }
    let text = if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    };
    let key = format!("\0adopted_iframe:{root_nid}");
    crate::document::ext_sheet_put(scope, &key, &text);
}

fn adopted_is_shadow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let host = prop_obj(scope, owner, "host")?;
    let nt = prop_i32(scope, host, "nodeType").unwrap_or(0);
    if nt == 1 {
        Some(host)
    } else {
        None
    }
}

fn adopted_update_owner_host_attr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    sheets: &[Local<'s, v8::Value>],
) {
    let Some(host) = adopted_is_shadow(scope, owner) else {
        return;
    };
    let mut tokens: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for s in sheets {
        let Some(sheet) = as_obj(*s) else {
            continue;
        };
        if prop_bool(scope, sheet, "disabled") {
            continue;
        }
        let info = adopted_analyze_sheet(scope, state, sheet);
        let tok = prop_str(scope, info, "token").unwrap_or_default();
        if !tok.is_empty() && seen.insert(tok.clone()) {
            tokens.push(tok);
        }
    }
    adopted_set_host_attr(scope, host, &tokens);
}

fn adopted_put_shadow_host_text(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    last_shadow_map: Local<'_, v8::Map>,
    hnid: u32,
    s_text: &str,
) {
    let hk = v8::Integer::new_from_unsigned(scope, hnid);
    let prev = last_shadow_map
        .get(scope, hk.into())
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if s_text != prev {
        if s_text.is_empty() {
            let _ = last_shadow_map.delete(scope, hk.into());
        } else {
            let tv = v8_str(scope, s_text);
            let _ = last_shadow_map.set(scope, hk.into(), tv.into());
        }
        let key = format!("\0adopted_shadow:{hnid}");
        crate::document::ext_sheet_put(scope, &key, s_text);
    }
}

fn adopted_put_shadow_host_scoped(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    last_shadow_map: Local<'_, v8::Map>,
    hnid: u32,
    lines: Vec<String>,
) {
    let mut s_seen: HashSet<String> = HashSet::new();
    let mut s_dedup: Vec<String> = Vec::new();
    for line in lines.into_iter().rev() {
        if s_seen.insert(line.clone()) {
            s_dedup.push(line);
        }
    }
    s_dedup.reverse();
    let s_text = if s_dedup.is_empty() {
        String::new()
    } else {
        format!("{}\n", s_dedup.join("\n"))
    };
    adopted_put_shadow_host_text(scope, global, last_shadow_map, hnid, &s_text);
}

fn adopted_owner_sheets<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Value>> {
    let mut sheets = Vec::new();
    if let Some(arr) = prop_arr(scope, owner, "_adoptedStyleSheets") {
        let capped = arr.length().min(65_536);
        sheets.reserve(capped.min(1_024) as usize);
        for i in 0..capped {
            if let Some(sv) = arr.get_index(scope, i) {
                sheets.push(sv);
            }
        }
    }
    sheets
}

/// Update ONLY a single shadow root's host attribute and `\0adopted_shadow:{hnid}`
/// entry in O(owner's sheets), without touching any other shadow root.
fn adopted_sync_owner_shadow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    state: Local<'s, v8::Object>,
    owner: Local<'s, v8::Object>,
    host: Local<'s, v8::Object>,
    items: &[Local<'s, v8::Value>],
) {
    adopted_update_owner_host_attr(scope, state, owner, items);
    let (Some(hnid), Some(last_shadow_map)) = (
        crate::dom_wrapper::dom_node_nid(scope, host).and_then(|n| u32::try_from(n).ok()),
        prop_map(scope, state, "lastShadowByHost"),
    ) else {
        return;
    };
    let mut non_empty_infos: Vec<Local<'s, v8::Object>> = Vec::new();
    for item in items {
        let Some(sh) = as_obj(*item) else {
            continue;
        };
        if prop_bool(scope, sh, "disabled") {
            continue;
        }
        let info = adopted_analyze_sheet(scope, state, sh);
        let has_scoped = get_prop(scope, info, "shadowScopedText")
            .filter(|v| v.is_string())
            .is_some_and(|v| !v.to_rust_string_lossy(scope).is_empty());
        if has_scoped {
            non_empty_infos.push(info);
        }
    }
    if non_empty_infos.is_empty() {
        adopted_put_shadow_host_text(scope, global, last_shadow_map, hnid, "");
    } else if non_empty_infos.len() == 1 {
        let txt = prop_str(scope, non_empty_infos[0], "shadowScopedText").unwrap_or_default();
        adopted_put_shadow_host_text(scope, global, last_shadow_map, hnid, &txt);
    } else {
        let mut scoped_lines = Vec::new();
        for info in non_empty_infos {
            if let Some(lines) = prop_arr(scope, info, "shadowScopedLines") {
                for li in 0..lines.length() {
                    if let Some(lv) = lines.get_index(scope, li) {
                        scoped_lines.push(lv.to_rust_string_lossy(scope));
                    }
                }
            }
        }
        adopted_put_shadow_host_scoped(scope, global, last_shadow_map, hnid, scoped_lines);
    }
}

fn adopted_update_sheet_owners<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'s, v8::Object>,
    owner: Local<'s, v8::Object>,
    prev_items: &[Local<'s, v8::Value>],
    items: &[Local<'s, v8::Value>],
) {
    let Some(map) = prop_map(scope, state, "sheetOwners") else {
        return;
    };
    for prev in prev_items {
        if items.iter().any(|cur| cur.strict_equals(*prev)) {
            continue;
        }
        if let Some(set) = map.get(scope, *prev).and_then(as_set) {
            let _ = set.delete(scope, owner.into());
            if set.size() == 0 {
                let _ = map.delete(scope, *prev);
            }
        }
    }
    for cur in items {
        if prev_items.iter().any(|prev| prev.strict_equals(*cur)) {
            continue;
        }
        let set = map.get(scope, *cur).and_then(as_set).unwrap_or_else(|| {
            let s = v8::Set::new(scope);
            let _ = map.set(scope, *cur, s.into());
            s
        });
        let _ = set.add(scope, owner.into());
    }
}

/// Rebuild ONLY the document-level `\0adopted` stylesheet (`docLines` +
/// shadow `:host` rules) and active sheet sets. Never re-extracts per-host
/// `shadowScopedLines` for untouched shadow roots, and deduplicates shared
/// `:host` tokens while walking owners in reverse so 200 shadow roots sharing
/// one `:host` sheet pay O(1) string conversions.
fn adopted_sync_global(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
) {
    let Some(owners_set) = prop_set(scope, state, "owners") else {
        return;
    };
    let owners_arr = owners_set.as_array(scope);
    let next_doc = v8::Set::new(scope);
    let next_shadow = v8::Set::new(scope);
    let next_host_tokens = v8::Set::new(scope);
    let mut seen_host_tokens: HashSet<String> = HashSet::new();
    let mut seen_lines: HashSet<String> = HashSet::new();
    let mut dedup_rev: Vec<String> = Vec::new();

    for oi in (0..owners_arr.length()).rev() {
        let Some(owner) = idx_obj(scope, owners_arr, oi) else {
            continue;
        };
        let is_shadow = adopted_is_shadow(scope, owner).is_some();
        if !is_shadow && adopted_iframe_root_nid(scope, owner).is_some() {
            continue;
        }
        let sheets = adopted_owner_sheets(scope, owner);
        let active_set = if is_shadow { next_shadow } else { next_doc };
        for sv in sheets.into_iter().rev() {
            let Some(sheet) = as_obj(sv) else {
                continue;
            };
            if prop_bool(scope, sheet, "disabled") {
                continue;
            }
            let _ = active_set.add(scope, sheet.into());
            let info = adopted_analyze_sheet(scope, state, sheet);
            if is_shadow {
                let Some(tok_v) = get_prop(scope, info, "token").filter(|v| v.is_string()) else {
                    continue;
                };
                let tok_s = tok_v.to_rust_string_lossy(scope);
                if tok_s.is_empty() || !seen_host_tokens.insert(tok_s) {
                    continue;
                }
                let _ = next_host_tokens.add(scope, tok_v);
                if let Some(lines) = prop_arr(scope, info, "shadowHostLines") {
                    for li in (0..lines.length()).rev() {
                        if let Some(lv) = lines.get_index(scope, li) {
                            let s = lv.to_rust_string_lossy(scope);
                            if seen_lines.insert(s.clone()) {
                                dedup_rev.push(s);
                            }
                        }
                    }
                }
            } else if let Some(lines) = prop_arr(scope, info, "docLines") {
                for li in (0..lines.length()).rev() {
                    if let Some(lv) = lines.get_index(scope, li) {
                        let s = lv.to_rust_string_lossy(scope);
                        if seen_lines.insert(s.clone()) {
                            dedup_rev.push(s);
                        }
                    }
                }
            }
        }
    }
    set_prop(scope, state, "activeDocSheets", next_doc.into());
    set_prop(scope, state, "activeShadowSheets", next_shadow.into());
    set_prop(scope, state, "emittedHostTokens", next_host_tokens.into());

    dedup_rev.reverse();
    let text = if dedup_rev.is_empty() {
        String::new()
    } else {
        format!("{}\n", dedup_rev.join("\n"))
    };
    let last_text = prop_str(scope, state, "lastText").unwrap_or_default();
    if text == last_text {
        return;
    }
    set_prop_str(scope, state, "lastText", &text);
    crate::document::ext_sheet_put(scope, "\0adopted", &text);
}

fn adopted_sync<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    state: Local<'s, v8::Object>,
) {
    let Some(owners_set) = prop_set(scope, state, "owners") else {
        return;
    };
    let owners_arr = owners_set.as_array(scope);
    let mut active_hosts: HashSet<u32> = HashSet::new();
    for oi in 0..owners_arr.length() {
        let Some(owner) = idx_obj(scope, owners_arr, oi) else {
            continue;
        };
        if let Some(host) = adopted_is_shadow(scope, owner) {
            let sheets = adopted_owner_sheets(scope, owner);
            adopted_sync_owner_shadow(scope, global, state, owner, host, &sheets);
            if let Some(hnid) =
                crate::dom_wrapper::dom_node_nid(scope, host).and_then(|n| u32::try_from(n).ok())
            {
                active_hosts.insert(hnid);
            }
        } else if let Some(rnid) = adopted_iframe_root_nid(scope, owner) {
            let sheets = adopted_owner_sheets(scope, owner);
            adopted_sync_owner_iframe(scope, state, rnid, &sheets);
        }
    }
    if let Some(last_shadow_map) = prop_map(scope, state, "lastShadowByHost") {
        let entries = last_shadow_map.as_array(scope);
        let mut stale_hosts: Vec<u32> = Vec::new();
        let mut idx = 0u32;
        while idx + 1 < entries.length() {
            if let Some(hnid) = idx_u32(scope, entries, idx) {
                if !active_hosts.contains(&hnid) {
                    stale_hosts.push(hnid);
                }
            }
            idx += 2;
        }
        for hnid in stale_hosts {
            adopted_put_shadow_host_text(scope, global, last_shadow_map, hnid, "");
        }
    }
    adopted_sync_global(scope, global, state);
}

fn adopted_resync_single_sheet<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    state: Local<'s, v8::Object>,
    sh: Local<'s, v8::Object>,
) {
    let prev_had_host = adopted_cache_get(scope, state, sh)
        .and_then(|info| get_prop(scope, info, "token"))
        .filter(|v| v.is_string())
        .is_some_and(|v| !v.to_rust_string_lossy(scope).is_empty());
    let pk = adopted_cache_priv(scope);
    let _ = sh.delete_private(scope, pk);

    let Some(owners_set) = prop_map(scope, state, "sheetOwners")
        .and_then(|m| m.get(scope, sh.into()))
        .and_then(as_set)
    else {
        // Sheet is not adopted by any Document or ShadowRoot — O(1) no-op.
        return;
    };
    if owners_set.size() == 0 {
        return;
    }
    let disabled = prop_bool(scope, sh, "disabled");
    if disabled && !adopted_sheet_is_active(scope, state, sh) {
        return;
    }
    let new_has_host = !disabled && {
        let info = adopted_analyze_sheet(scope, state, sh);
        get_prop(scope, info, "token")
            .filter(|v| v.is_string())
            .is_some_and(|v| !v.to_rust_string_lossy(scope).is_empty())
    };
    let owners_arr = owners_set.as_array(scope);
    let mut has_doc_owner = false;
    for i in 0..owners_arr.length() {
        let Some(owner) = idx_obj(scope, owners_arr, i) else {
            continue;
        };
        if let Some(host) = adopted_is_shadow(scope, owner) {
            let sheets = adopted_owner_sheets(scope, owner);
            adopted_sync_owner_shadow(scope, global, state, owner, host, &sheets);
        } else if let Some(rnid) = adopted_iframe_root_nid(scope, owner) {
            let sheets = adopted_owner_sheets(scope, owner);
            adopted_sync_owner_iframe(scope, state, rnid, &sheets);
        } else {
            has_doc_owner = true;
        }
    }
    if has_doc_owner || prev_had_host || new_has_host || disabled {
        adopted_sync_global(scope, global, state);
    }
}

webidl_cb!(pub(crate) fn cb_adopted_resync(scope, global, args) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let state = read_slot_obj(scope, global, slot)?;
    let next_gen = prop_i32(scope, state, "resyncGen")
        .unwrap_or(0)
        .wrapping_add(1);
    set_prop_i32(scope, state, "resyncGen", next_gen);
    if args.length() >= 1 {
        if let Some(sh) = as_obj(args.get(0)) {
            adopted_resync_single_sheet(scope, global, state, sh);
            return None;
        }
    } else {
        let next_epoch = prop_i32(scope, state, "cacheEpoch")
            .unwrap_or(0)
            .wrapping_add(1);
        set_prop_i32(scope, state, "cacheEpoch", next_epoch);
    }
    let has_owners = prop_set(scope, state, "owners")
        .map(|s| s.size() > 0)
        .unwrap_or(false);
    if has_owners {
        adopted_sync(scope, global, state);
    }
});

fn throw_dom_in_owner_realm(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) {
    let owner_doc = if prop_i32(scope, owner, "nodeType") == Some(9) {
        Some(owner)
    } else {
        get_prop(scope, owner, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(as_obj)
    };
    if let Some(de_ctor) = owner_doc
        .and_then(|d| prop_obj(scope, d, "_win"))
        .and_then(|w| prop_fn(scope, w, "DOMException"))
    {
        let mv = v8_str(scope, msg);
        let nv = v8_str(scope, name);
        if let Some(err) = de_ctor.new_instance(scope, &[mv.into(), nv.into()]) {
            scope.throw_exception(err.into());
            return;
        }
    }
    throw_dom_exception(scope, msg, name);
}

fn same_doc_family(
    scope: &mut v8::PinScope<'_, '_>,
    a: Local<'_, v8::Value>,
    b: Local<'_, v8::Value>,
) -> bool {
    let r1 = as_obj(a)
        .and_then(|o| get_prop(scope, o, "_templateParentDoc"))
        .filter(|v| v.is_object() && !v.is_null())
        .unwrap_or(a);
    let r2 = as_obj(b)
        .and_then(|o| get_prop(scope, o, "_templateParentDoc"))
        .filter(|v| v.is_object() && !v.is_null())
        .unwrap_or(b);
    r1.strict_equals(r2)
}

fn validate_adopted_sheet(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    item: Local<'_, v8::Value>,
) -> bool {
    let css_ctor = prop_obj(scope, global, "CSSStyleSheet");
    let ok = css_ctor
        .and_then(|c| item.instance_of(scope, c))
        .unwrap_or(false);
    if !ok {
        let cname = prop_obj(scope, owner, "constructor")
            .and_then(|c| get_prop(scope, c, "name"))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "undefined".to_string());
        throw_type_error(
            scope,
            &format!(
                "Failed to set the 'adoptedStyleSheets' property on '{cname}': Failed to convert value to 'CSSStyleSheet'."
            ),
        );
        return false;
    }
    let Some(sh_obj) = as_obj(item) else {
        return false;
    };
    if !prop_bool(scope, sh_obj, "_constructed") {
        throw_dom_in_owner_realm(
            scope,
            owner,
            "Failed to set the 'adoptedStyleSheets' property: Can't adopt non-constructed stylesheets.",
            "NotAllowedError",
        );
        return false;
    }
    let owner_doc: Option<Local<v8::Value>> = if prop_i32(scope, owner, "nodeType") == Some(9) {
        Some(owner.into())
    } else {
        get_prop(scope, owner, "ownerDocument").filter(|v| v.is_object() && !v.is_null())
    };
    if let (Some(od), Some(cd)) = (
        owner_doc,
        get_prop(scope, sh_obj, "_ctorDoc").filter(|v| v.is_object() && !v.is_null()),
    ) {
        if !same_doc_family(scope, od, cd) {
            throw_dom_in_owner_realm(
                scope,
                owner,
                "Failed to set the 'adoptedStyleSheets' property: Sharing constructed stylesheets in multiple documents is not allowed.",
                "NotAllowedError",
            );
            return false;
        }
    }
    true
}

fn ensure_backing_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
        st.has_adopted_sheets.set(true);
    });
    if let Some(a) = prop_arr(scope, owner, "_adoptedStyleSheets") {
        return a;
    }
    let a = v8::Array::new(scope, 0);
    install_hidden_val(scope, owner, "_adoptedStyleSheets", a.into());
    a
}

fn write_backing_arr_safe(
    scope: &mut v8::PinScope<'_, '_>,
    backing: Local<'_, v8::Array>,
    items: &[Local<'_, v8::Value>],
) {
    let new_len = items.len() as u32;
    for (i, &item) in items.iter().enumerate() {
        let k = v8_str(scope, &i.to_string());
        let _ = backing.create_data_property(scope, k.into(), item);
    }
    let lk = v8_str(scope, "length");
    let lv = v8::Integer::new_from_unsigned(scope, new_len);
    let _ = backing.set(scope, lk.into(), lv.into());
}

pub(crate) fn get_or_create_adopted_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    owner: Local<'s, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(p) = get_prop(scope, owner, "_adoptedProxy").filter(|v| v.is_object()) {
        return p;
    }
    let backing = ensure_backing_arr(scope, owner);
    let Some(state) = priv_get_obj(scope, global, b"diting#g:adoptedState") else {
        return backing.into();
    };
    let handler = v8::Object::new(scope);
    for (trap_name, tag) in [("set", 0i32), ("deleteProperty", 1), ("defineProperty", 2)] {
        let ctx = v8::Array::new(scope, 4);
        arr_set_data(scope, ctx, 0, state.into());
        arr_set_data(scope, ctx, 1, owner.into());
        arr_set_data(scope, ctx, 2, backing.into());
        arr_set_data(scope, ctx, 3, v8::Integer::new(scope, tag).into());
        let f = mk_fn(scope, cb_adopted_proxy_trap, trap_name, 3, ctx.into());
        set_prop(scope, handler, trap_name, f.into());
    }
    if let Some(proxy) =
        crate::webidl::core::dispatch::new_platform_proxy(scope, backing.into(), handler)
    {
        install_hidden_val(scope, owner, "_adoptedProxy", proxy.into());
        proxy.into()
    } else {
        backing.into()
    }
}

fn adopted_resync_proxy_owner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    state: Local<'s, v8::Object>,
    owner: Local<'s, v8::Object>,
    prev_items: &[Local<'s, v8::Value>],
) {
    let items = adopted_owner_sheets(scope, owner);
    if let Some(owners_set) = prop_set(scope, state, "owners") {
        if !items.is_empty() {
            let _ = owners_set.add(scope, owner.into());
        } else {
            let _ = owners_set.delete(scope, owner.into());
            if let Some(h) = adopted_is_shadow(scope, owner) {
                adopted_set_host_attr(scope, h, &[]);
            }
        }
    }
    adopted_update_sheet_owners(scope, state, owner, prev_items, &items);
    if let Some(host) = adopted_is_shadow(scope, owner) {
        adopted_sync_owner_shadow(scope, global, state, owner, host, &items);
    } else if let Some(rnid) = adopted_iframe_root_nid(scope, owner) {
        adopted_sync_owner_iframe(scope, state, rnid, &items);
        return;
    }
    adopted_sync_global(scope, global, state);
}

webidl_cb!(pub(crate) fn cb_adopted_proxy_trap(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let (Some(state), Some(owner), Some(backing)) = (
        idx_obj(scope, ctx, 0),
        idx_obj(scope, ctx, 1),
        idx_arr(scope, ctx, 2),
    ) else {
        return None;
    };
    let tag = idx_i32(scope, ctx, 3).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let prop = args.get(1);
    let prop_s = if prop.is_symbol() {
        String::new()
    } else {
        prop.to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    match tag {
        0 => {
            let val = args.get(2);
            if prop_s == "length" {
                let Some(new_len) = val.uint32_value(scope) else {
                    throw_type_error(scope, "Invalid ObservableArray length.");
                    return None;
                };
                let old_len = backing.length();
                if new_len > old_len {
                    throw_type_error(scope, "Cannot increase length of ObservableArray.");
                    return None;
                }
                let prev_items = adopted_owner_sheets(scope, owner);
                let lk = v8_str(scope, "length");
                let lv = v8::Integer::new_from_unsigned(scope, new_len);
                let _ = backing.set(scope, lk.into(), lv.into());
                adopted_resync_proxy_owner(scope, global, state, owner, &prev_items);
                rv.set_bool(true);
                return None;
            }
            if let Some(idx) = parse_array_index(&prop_s) {
                if idx > backing.length() {
                    throw_type_error(scope, "Invalid index for ObservableArray.");
                    return None;
                }
                if !validate_adopted_sheet(scope, global, owner, val) {
                    return None;
                }
                let prev_items = adopted_owner_sheets(scope, owner);
                let k = v8_str(scope, &prop_s);
                let _ = backing.create_data_property(scope, k.into(), val);
                adopted_resync_proxy_owner(scope, global, state, owner, &prev_items);
                rv.set_bool(true);
                return None;
            }
            if let Some(refl) = prop_obj(scope, global, "Reflect") {
                if let Some(r) = call_method(scope, refl, "set", &[backing.into(), prop, val]) {
                    rv.set(r);
                    return None;
                }
            }
            rv.set_bool(false);
        }
        1 => {
            if let Some(idx) = parse_array_index(&prop_s) {
                let old_len = backing.length();
                if old_len > 0 && idx == old_len - 1 {
                    let prev_items = adopted_owner_sheets(scope, owner);
                    let _ = backing.delete_index(scope, idx);
                    let lk = v8_str(scope, "length");
                    let lv = v8::Integer::new_from_unsigned(scope, idx);
                    let _ = backing.set(scope, lk.into(), lv.into());
                    adopted_resync_proxy_owner(scope, global, state, owner, &prev_items);
                    rv.set_bool(true);
                } else {
                    rv.set_bool(false);
                }
                return None;
            }
            if let Some(refl) = prop_obj(scope, global, "Reflect") {
                if let Some(r) = call_method(scope, refl, "deleteProperty", &[backing.into(), prop])
                {
                    rv.set(r);
                    return None;
                }
            }
            rv.set_bool(false);
        }
        _ => {
            let desc = args.get(2);
            if prop_s == "length" || parse_array_index(&prop_s).is_some() {
                if let Some(do_obj) = as_obj(desc) {
                    let gk = v8_str(scope, "get");
                    let sk = v8_str(scope, "set");
                    if do_obj.has(scope, gk.into()).unwrap_or(false)
                        || do_obj.has(scope, sk.into()).unwrap_or(false)
                    {
                        throw_type_error(scope, "ObservableArray index cannot be an accessor.");
                        return None;
                    }
                    if let Some(idx) = parse_array_index(&prop_s) {
                        if idx > backing.length() {
                            rv.set_bool(false);
                            return None;
                        }
                        let val = get_prop(scope, do_obj, "value")
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        if !validate_adopted_sheet(scope, global, owner, val) {
                            return None;
                        }
                        let prev_items = adopted_owner_sheets(scope, owner);
                        let k = v8_str(scope, &prop_s);
                        let _ = backing.create_data_property(scope, k.into(), val);
                        adopted_resync_proxy_owner(scope, global, state, owner, &prev_items);
                        rv.set_bool(true);
                        return None;
                    }
                }
            }
            if let Some(refl) = prop_obj(scope, global, "Reflect") {
                if let Some(r) =
                    call_method(scope, refl, "defineProperty", &[backing.into(), prop, desc])
                {
                    rv.set(r);
                    return None;
                }
            }
            rv.set_bool(false);
        }
    }
});

webidl_cb!(pub(crate) fn cb_adopted_set(scope, global, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let Some(owner) = as_obj(args.get(0)) else {
        return;
    };
    let sheets_arg = args.get(1);
    let items: Vec<Local<v8::Value>> = if sheets_arg.is_null_or_undefined() {
        Vec::new()
    } else {
        let Some(v) = collect_iterable(scope, sheets_arg) else {
            return;
        };
        v
    };
    for item in &items {
        if !validate_adopted_sheet(scope, global, owner, *item) {
            return;
        }
    }

    let prev_items: Vec<Local<v8::Value>> = adopted_owner_sheets(scope, owner);
    let prev_len = prev_items.len() as u32;
    let is_prefix = prev_items.len() <= items.len()
        && prev_items
            .iter()
            .zip(items.iter())
            .all(|(a, b)| a.strict_equals(*b));
    let backing = ensure_backing_arr(scope, owner);
    write_backing_arr_safe(scope, backing, &items);
    let list = get_or_create_adopted_proxy(scope, global, owner);
    let host_opt = adopted_is_shadow(scope, owner);

    if let Some(owners_set) = prop_set(scope, state, "owners") {
        if !items.is_empty() {
            let _ = owners_set.add(scope, owner.into());
        } else {
            let _ = owners_set.delete(scope, owner.into());
            if let Some(h) = host_opt {
                adopted_set_host_attr(scope, h, &[]);
            }
        }
    }
    adopted_update_sheet_owners(scope, state, owner, &prev_items, &items);

    // Shadow-root updates ONLY affect this shadow host's `\0adopted_shadow:{hnid}`
    // and host token attribute, and at most the global `:host` rules in `\0adopted`.
    // Never scan untouched shadow roots when a single shadow root mutates its sheets.
    if let Some(host) = host_opt {
        adopted_sync_owner_shadow(scope, global, state, owner, host, &items);
        if is_prefix && !items.is_empty() {
            if let (Some(active_set), Some(emitted_tokens)) = (
                prop_set(scope, state, "activeShadowSheets"),
                prop_set(scope, state, "emittedHostTokens"),
            ) {
                let prev_has_host = prev_items.iter().any(|item| {
                    let Some(sh) = as_obj(*item) else {
                        return false;
                    };
                    if prop_bool(scope, sh, "disabled") {
                        return false;
                    }
                    let info = adopted_analyze_sheet(scope, state, sh);
                    get_prop(scope, info, "token")
                        .filter(|v| v.is_string())
                        .is_some_and(|v| !v.to_rust_string_lossy(scope).is_empty())
                });
                let mut can_fast = true;
                let mut new_host_lines: Vec<String> = Vec::new();
                let mut new_host_tokens: Vec<Local<v8::Value>> = Vec::new();
                let mut seen_new_tokens: HashSet<String> = HashSet::new();
                for item in &items[prev_items.len()..] {
                    let Some(sh) = as_obj(*item) else {
                        continue;
                    };
                    if prop_bool(scope, sh, "disabled") {
                        continue;
                    }
                    let sheet_info = adopted_analyze_sheet(scope, state, sh);
                    let host_lines_len = prop_arr(scope, sheet_info, "shadowHostLines")
                        .map(|a| a.length())
                        .unwrap_or(0);
                    if host_lines_len == 0 {
                        continue;
                    }
                    let tok_v = get_prop(scope, sheet_info, "token")
                        .filter(|v| v.is_string())
                        .unwrap_or_else(|| v8_str(scope, "").into());
                    let tok_s = tok_v.to_rust_string_lossy(scope);
                    let already_emitted = emitted_tokens.has(scope, tok_v).unwrap_or(false)
                        || seen_new_tokens.contains(&tok_s);
                    if already_emitted {
                        if prev_has_host {
                            can_fast = false;
                            break;
                        }
                    } else {
                        seen_new_tokens.insert(tok_s);
                        new_host_tokens.push(tok_v);
                        if let Some(lines) = prop_arr(scope, sheet_info, "shadowHostLines") {
                            for li in 0..lines.length() {
                                if let Some(lv) = lines.get_index(scope, li) {
                                    new_host_lines.push(lv.to_rust_string_lossy(scope));
                                }
                            }
                        }
                    }
                }
                if can_fast {
                    for item in &items[prev_items.len()..] {
                        if let Some(sh) = as_obj(*item) {
                            if !prop_bool(scope, sh, "disabled") {
                                let _ = active_set.add(scope, sh.into());
                            }
                        }
                    }
                    if !new_host_lines.is_empty() {
                        for tok_v in new_host_tokens {
                            let _ = emitted_tokens.add(scope, tok_v);
                        }
                        let mut next_text = prop_str(scope, state, "lastText").unwrap_or_default();
                        let mut seen_append: HashSet<String> = HashSet::new();
                        let mut dedup_append: Vec<String> = Vec::new();
                        for line in new_host_lines.into_iter().rev() {
                            if seen_append.insert(line.clone()) {
                                dedup_append.push(line);
                            }
                        }
                        dedup_append.reverse();
                        for line in dedup_append {
                            next_text.push_str(&line);
                            next_text.push('\n');
                        }
                        set_prop_str(scope, state, "lastText", &next_text);
                        crate::document::ext_sheet_put(scope, "\0adopted", &next_text);
                    }
                    rv.set(list);
                    return;
                }
            }
        } else {
            let touches_host_rules = prev_items.iter().chain(items.iter()).any(|item| {
                let Some(sh) = as_obj(*item) else {
                    return false;
                };
                let info = adopted_analyze_sheet(scope, state, sh);
                get_prop(scope, info, "token")
                    .filter(|v| v.is_string())
                    .is_some_and(|v| !v.to_rust_string_lossy(scope).is_empty())
            });
            if !touches_host_rules {
                if let Some(active_set) = prop_set(scope, state, "activeShadowSheets") {
                    for item in &items {
                        if let Some(sh) = as_obj(*item) {
                            if !prop_bool(scope, sh, "disabled") {
                                let _ = active_set.add(scope, sh.into());
                            }
                        }
                    }
                }
                rv.set(list);
                return;
            }
        }
        adopted_sync_global(scope, global, state);
        rv.set(list);
        return;
    }

    if let Some(rnid) = adopted_iframe_root_nid(scope, owner) {
        adopted_sync_owner_iframe(scope, state, rnid, &items);
        rv.set(list);
        return;
    }

    if is_prefix && !items.is_empty() && prev_len == 0 {
        if let Some(active_set) = prop_set(scope, state, "activeDocSheets") {
            let mut all_known = true;
            for item in &items {
                if let Some(sh) = as_obj(*item) {
                    let dis = prop_bool(scope, sh, "disabled");
                    if !dis && !active_set.has(scope, sh.into()).unwrap_or(false) {
                        all_known = false;
                        break;
                    }
                }
            }
            if all_known {
                rv.set(list);
                return;
            }
        }
    }
    adopted_sync_global(scope, global, state);
    rv.set(list);
});

fn adopted_sheet_is_active(
    scope: &mut v8::PinScope<'_, '_>,
    state: Local<'_, v8::Object>,
    sheet: Local<'_, v8::Object>,
) -> bool {
    prop_set(scope, state, "activeDocSheets")
        .and_then(|s| s.has(scope, sheet.into()))
        .unwrap_or(false)
        || prop_set(scope, state, "activeShadowSheets")
            .and_then(|s| s.has(scope, sheet.into()))
            .unwrap_or(false)
}

webidl_cb!(pub(crate) fn cb_adopted_wrap_method(scope, global, args, mut rv) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let entry = read_slot_obj(scope, global, slot)?;
    let op = prop_i32(scope, entry, "op").unwrap_or(-1);
    if !super::css_rules_sheet::check_css_sheet_arity(scope, &mut rv, args.length(), op) {
        return None;
    }
    let orig = prop_fn(scope, entry, "orig")?;
    let state = prop_obj(scope, entry, "state")?;
    let gen_before = prop_i32(scope, state, "resyncGen").unwrap_or(0);
    let this = args.this();
    let res = crate::webidl::finalize::finalize_ladders::call_forwarded(scope, orig, this.into(), &args)?;
    let gen_after = prop_i32(scope, state, "resyncGen").unwrap_or(0);
    // If `orig` already invoked `_cssomChanged -> __adoptedResync(this)`, skip
    // duplicating the sheet resync pass.
    if gen_after == gen_before {
        adopted_resync_single_sheet(scope, global, state, this);
    }
    rv.set(res);
});

webidl_cb!(
    /// `ShadowRoot.prototype.styleSheets`: returns a `StyleSheetList` containing
    /// only `<style>` / `<link rel="stylesheet">` sheets inside the shadow tree,
    /// strictly EXCLUDING `adoptedStyleSheets`.
    pub(crate) fn cb_shadow_stylesheets_get(scope, global, args, mut rv) {
        let this = args.this();
        let sheets = v8::Array::new(scope, 0);
        let mut idx = 0u32;
        let qsel = v8_str(scope, "style, link");
        if let Some(list) =
            call_method(scope, this, "querySelectorAll", &[qsel.into()]).and_then(as_obj)
        {
            let len = prop_u32(scope, list, "length").unwrap_or(0);
            for i in 0..len {
                let Some(el) = list.get_index(scope, i) else {
                    continue;
                };
                if let Some(sh) = call_global(scope, global, "_elementSheet", &[el])
                    .filter(|v| v.is_object() && !v.is_null())
                {
                    let _ = sheets.set_index(scope, idx, sh);
                    idx += 1;
                }
            }
        }
        let out =
            call_global(scope, global, "_sheetList", &[sheets.into()]).unwrap_or_else(|| sheets.into());
        rv.set(out);
    }
);

pub fn install_adopted_sheets(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let state = v8::Object::new(scope);
    let owners = v8::Set::new(scope);
    let sheet_owners = v8::Map::new(scope);
    let host_tokens = v8::Map::new(scope);
    let active_doc = v8::Set::new(scope);
    let active_shadow = v8::Set::new(scope);
    let emitted_host_tokens = v8::Set::new(scope);
    let last_shadow_by_host = v8::Map::new(scope);
    let zero = v8::Integer::new(scope, 0);
    let empty = v8_str(scope, "");
    set_prop(scope, state, "owners", owners.into());
    set_prop(scope, state, "sheetOwners", sheet_owners.into());
    set_prop(scope, state, "resyncGen", zero.into());
    set_prop(scope, state, "cacheEpoch", zero.into());
    set_prop(scope, state, "hostSeq", zero.into());
    set_prop(scope, state, "hostGroupTokens", host_tokens.into());
    set_prop(scope, state, "activeDocSheets", active_doc.into());
    set_prop(scope, state, "activeShadowSheets", active_shadow.into());
    set_prop(
        scope,
        state,
        "emittedHostTokens",
        emitted_host_tokens.into(),
    );
    set_prop(scope, state, "lastShadowByHost", last_shadow_by_host.into());
    set_prop(scope, state, "lastText", empty.into());

    let state_slot = alloc_patch_slot(scope, global, state.into());
    let state_v: Local<v8::Value> = v8::Integer::new(scope, state_slot).into();

    let f_resync = mk_fn(scope, cb_adopted_resync, "__adoptedResync", 0, state_v);
    let f_set = mk_fn(scope, cb_adopted_set, "__adoptedSet", 2, state_v);
    set_prop(scope, global, "__adoptedResync", f_resync.into());
    set_prop(scope, global, "__adoptedSet", f_set.into());
    priv_set(scope, global, b"diting#g:adoptedState", state.into());

    if let Some(cs_proto) = prop_obj(scope, global, "CSSStyleSheet")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        for (name, op) in [
            ("insertRule", 0),
            ("deleteRule", 1),
            ("replace", 2),
            ("replaceSync", 3),
            ("addRule", -1),
            ("removeRule", -1),
        ] {
            let Some(orig) = prop_fn(scope, cs_proto, name) else {
                continue;
            };
            let entry = v8::Object::new(scope);
            set_prop(scope, entry, "orig", orig.into());
            set_prop(scope, entry, "state", state.into());
            set_prop_i32(scope, entry, "op", op);
            let eslot = alloc_patch_slot(scope, global, entry.into());
            let ev: Local<v8::Value> = v8::Integer::new(scope, eslot).into();
            let wrapped = mk_fn(scope, cb_adopted_wrap_method, name, 0, ev);
            let k = v8_str(scope, name);
            let mut d = v8::PropertyDescriptor::new_from_value_writable(wrapped.into(), true);
            d.set_configurable(true);
            let _ = cs_proto.define_property(scope, k.into(), &d);
            let _ = call_global(scope, global, "_markNative", &[wrapped.into()]);
        }
    }

    if let Some(sr_proto) = prop_obj(scope, global, "ShadowRoot")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        def_acc_data(
            scope,
            sr_proto,
            "styleSheets",
            cb_shadow_stylesheets_get,
            None,
            None,
        );
    }
    crate::webidl::html::htmlelem_form_iframe::extra::install_wave4_form_and_scroll_patches(
        scope, global,
    );
}

pub(crate) fn is_text_entry_element(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let tag = get_prop(scope, el, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    if tag == "textarea" {
        return true;
    }
    if tag == "input" {
        let tk = v8_str(scope, "type");
        let t = call_method(scope, el, "getAttribute", &[tk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_else(|| "text".to_string());
        return !matches!(
            t.as_str(),
            "button"
                | "submit"
                | "reset"
                | "image"
                | "checkbox"
                | "radio"
                | "range"
                | "color"
                | "file"
                | "hidden"
        );
    }
    let ck = v8_str(scope, "contenteditable");
    call_method(scope, el, "getAttribute", &[ck.into()])
        .filter(|v| v.is_string())
        .is_some_and(|v| {
            matches!(
                v.to_rust_string_lossy(scope)
                    .trim()
                    .to_ascii_lowercase()
                    .as_str(),
                "" | "true" | "plaintext-only"
            )
        })
}

webidl_cb!(pub(crate) fn cb_elem_focus_hook(scope, global, args) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let orig = crate::webidl::window::tail_dom_canvas::read_patch_slot(scope, global, slot).and_then(as_fn)?;
    let mut argv = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        argv.push(args.get(i));
    }
    let _ = orig.call(scope, this.into(), &argv);
});

webidl_cb!(pub(crate) fn cb_elem_blur_hook(scope, global, args) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let orig = crate::webidl::window::tail_dom_canvas::read_patch_slot(scope, global, slot).and_then(as_fn)?;
    orig.call(scope, this.into(), &[])?;
    let still_active = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "activeElement"))
        .is_some_and(|ae| ae.strict_equals(this.into()));
    if !still_active {
        crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
            d.set_focus_visible(-1, false, false, -1)
        });
    }
});
