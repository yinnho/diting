//! Phase D1h (part 2): Constructable `adoptedStyleSheets` (`Document` & `ShadowRoot`).
//!
//! Split out of `cssom_sheets_d1h.rs` to keep both modules well below the
//! 1,500-line module cap.

use std::collections::HashSet;
use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{
    call_global, call_method, collect_iterable, get_prop, set_prop, v8_str,
};
use super::convert::{throw_dom_exception, throw_type_error};
use super::css_rules_parse_d1m::{contains_bare_host, parse_array_index, replace_bare_host};
use super::cssom_sheets_d1h::read_slot_obj;
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_fn};
use super::finalize_window::{wm_get, wm_set};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm};

fn adopted_token_for_host_rules(
    scope: &mut v8::PinScope<'_, '_>,
    state: Local<'_, v8::Object>,
    host_key: &str,
) -> String {
    let Some(map) =
        get_prop(scope, state, "hostGroupTokens").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return String::new();
    };
    let hk = v8_str(scope, host_key);
    if let Some(existing) = map
        .get(scope, hk.into())
        .filter(|v| v.is_string() && !v.to_rust_string_lossy(scope).is_empty())
    {
        return existing.to_rust_string_lossy(scope);
    }
    let next_seq = get_prop(scope, state, "hostSeq")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        + 1;
    let sv = v8::Integer::new(scope, next_seq);
    set_prop(scope, state, "hostSeq", sv.into());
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
    let cache =
        get_prop(scope, state, "sheetCache").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(c) = cache {
        if let Some(hit) =
            wm_get(scope, c, sheet.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return hit;
        }
    }
    let base_url_opt = get_prop(scope, sheet, "_constructed")
        .is_some_and(|v| v.boolean_value(scope))
        .then(|| {
            get_prop(scope, sheet, "_baseURL")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        })
        .flatten();
    let global = scope.get_current_context().global(scope);
    let mut rule_texts: Vec<String> = Vec::new();
    let mut host_parts: Vec<String> = Vec::new();
    if let Some(rules) =
        get_prop(scope, sheet, "_rules").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..rules.length() {
            let Some(r) = rules
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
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
                t = super::iframe_scripts_d1l::resolve_relative_urls_in_css(scope, global, &t, bu);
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
        doc_lines.set_index(scope, i as u32, dl.into());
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
        shadow_host_arr.set_index(scope, i as u32, sv.into());
    }
    let shadow_scoped_arr = v8::Array::new(scope, shadow_scoped_lines.len() as i32);
    for (i, s) in shadow_scoped_lines.iter().enumerate() {
        let sv = v8_str(scope, s);
        shadow_scoped_arr.set_index(scope, i as u32, sv.into());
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
    if let Some(c) = cache {
        wm_set(scope, c, sheet.into(), info.into());
    }
    info
}

fn adopted_set_host_attr(
    scope: &mut v8::PinScope<'_, '_>,
    host: Local<'_, v8::Object>,
    tokens: &[String],
) {
    let next = tokens.join(" ");
    let cur = get_prop(scope, host, "_ditingCssHost")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if cur == next {
        return;
    }
    {
        v8::tc_scope!(let tc, scope);
        let nv = v8_str(tc, &next);
        set_prop(tc, host, "_ditingCssHost", nv.into());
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

fn adopted_is_shadow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let host =
        get_prop(scope, owner, "host").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let nt = get_prop(scope, host, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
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
        let Ok(sheet) = Local::<v8::Object>::try_from(*s) else {
            continue;
        };
        if get_prop(scope, sheet, "disabled")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            continue;
        }
        let info = adopted_analyze_sheet(scope, state, sheet);
        let tok = get_prop(scope, info, "token")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !tok.is_empty() && seen.insert(tok.clone()) {
            tokens.push(tok);
        }
    }
    adopted_set_host_attr(scope, host, &tokens);
}

fn adopted_put_shadow_host_text(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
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
        v8::tc_scope!(let tc, scope);
        let c = v8_str(tc, "ext_sheet_put");
        let k = v8_str(tc, &format!("\0adopted_shadow:{hnid}"));
        let tv_tc = v8_str(tc, s_text);
        let _ = call_global(tc, global, "_domRaw", &[c.into(), k.into(), tv_tc.into()]);
        if tc.has_caught() {
            tc.reset();
        }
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
    if let Some(arr) = get_prop(scope, owner, "_adoptedStyleSheets")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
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
        get_prop(scope, host, "_nid").and_then(|v| v.uint32_value(scope)),
        get_prop(scope, state, "lastShadowByHost").and_then(|v| Local::<v8::Map>::try_from(v).ok()),
    ) else {
        return;
    };
    let mut non_empty_infos: Vec<Local<'s, v8::Object>> = Vec::new();
    for item in items {
        let Ok(sh) = Local::<v8::Object>::try_from(*item) else {
            continue;
        };
        if get_prop(scope, sh, "disabled")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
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
        let txt = get_prop(scope, non_empty_infos[0], "shadowScopedText")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        adopted_put_shadow_host_text(scope, global, last_shadow_map, hnid, &txt);
    } else {
        let mut scoped_lines = Vec::new();
        for info in non_empty_infos {
            if let Some(lines) = get_prop(scope, info, "shadowScopedLines")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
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
    let Some(map) =
        get_prop(scope, state, "sheetOwners").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    for prev in prev_items {
        if items.iter().any(|cur| cur.strict_equals(*prev)) {
            continue;
        }
        if let Some(set) = map
            .get(scope, *prev)
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        {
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
        let set = map
            .get(scope, *cur)
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
            .unwrap_or_else(|| {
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
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
) {
    let Some(owners_set) =
        get_prop(scope, state, "owners").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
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
        let Some(owner) = owners_arr
            .get_index(scope, oi)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let is_shadow = adopted_is_shadow(scope, owner).is_some();
        let sheets = adopted_owner_sheets(scope, owner);
        let active_set = if is_shadow { next_shadow } else { next_doc };
        for sv in sheets.into_iter().rev() {
            let Ok(sheet) = Local::<v8::Object>::try_from(sv) else {
                continue;
            };
            if get_prop(scope, sheet, "disabled")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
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
                if let Some(lines) = get_prop(scope, info, "shadowHostLines")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    for li in (0..lines.length()).rev() {
                        if let Some(lv) = lines.get_index(scope, li) {
                            let s = lv.to_rust_string_lossy(scope);
                            if seen_lines.insert(s.clone()) {
                                dedup_rev.push(s);
                            }
                        }
                    }
                }
            } else if let Some(lines) =
                get_prop(scope, info, "docLines").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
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
    let last_text = get_prop(scope, state, "lastText")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if text == last_text {
        return;
    }
    let tv = v8_str(scope, &text);
    set_prop(scope, state, "lastText", tv.into());
    v8::tc_scope!(let tc, scope);
    let c = v8_str(tc, "ext_sheet_put");
    let k = v8_str(tc, "\0adopted");
    let _ = call_global(tc, global, "_domRaw", &[c.into(), k.into(), tv.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}

fn adopted_sync<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    state: Local<'s, v8::Object>,
) {
    let Some(owners_set) =
        get_prop(scope, state, "owners").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    let owners_arr = owners_set.as_array(scope);
    let mut active_hosts: HashSet<u32> = HashSet::new();
    for oi in 0..owners_arr.length() {
        let Some(owner) = owners_arr
            .get_index(scope, oi)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if let Some(host) = adopted_is_shadow(scope, owner) {
            let sheets = adopted_owner_sheets(scope, owner);
            adopted_sync_owner_shadow(scope, global, state, owner, host, &sheets);
            if let Some(hnid) = get_prop(scope, host, "_nid").and_then(|v| v.uint32_value(scope)) {
                active_hosts.insert(hnid);
            }
        }
    }
    if let Some(last_shadow_map) =
        get_prop(scope, state, "lastShadowByHost").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let entries = last_shadow_map.as_array(scope);
        let mut stale_hosts: Vec<u32> = Vec::new();
        let mut idx = 0u32;
        while idx + 1 < entries.length() {
            if let Some(hnid) = entries
                .get_index(scope, idx)
                .and_then(|k| k.uint32_value(scope))
            {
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
    let prev_had_host = get_prop(scope, state, "sheetCache")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| {
            let old =
                wm_get(scope, c, sh.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let _ = call_method(scope, c, "delete", &[sh.into()]);
            old
        })
        .and_then(|info| get_prop(scope, info, "token"))
        .filter(|v| v.is_string())
        .is_some_and(|v| !v.to_rust_string_lossy(scope).is_empty());

    let Some(owners_set) = get_prop(scope, state, "sheetOwners")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .and_then(|m| m.get(scope, sh.into()))
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        // Sheet is not adopted by any Document or ShadowRoot — O(1) no-op.
        return;
    };
    if owners_set.size() == 0 {
        return;
    }
    let disabled = get_prop(scope, sh, "disabled")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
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
        let Some(owner) = owners_arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if let Some(host) = adopted_is_shadow(scope, owner) {
            let sheets = adopted_owner_sheets(scope, owner);
            adopted_sync_owner_shadow(scope, global, state, owner, host, &sheets);
        } else {
            has_doc_owner = true;
        }
    }
    if has_doc_owner || prev_had_host || new_has_host || disabled {
        adopted_sync_global(scope, global, state);
    }
}

pub(super) unsafe extern "C" fn cb_adopted_resync(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let next_gen = get_prop(scope, state, "resyncGen")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        .wrapping_add(1);
    let gv = v8::Integer::new(scope, next_gen);
    set_prop(scope, state, "resyncGen", gv.into());
    if args.length() >= 1 {
        if let Ok(sh) = Local::<v8::Object>::try_from(args.get(0)) {
            adopted_resync_single_sheet(scope, global, state, sh);
            return;
        }
    } else if let Some(fresh) = new_wm(scope, global) {
        set_prop(scope, state, "sheetCache", fresh.into());
    }
    let has_owners = get_prop(scope, state, "owners")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .map(|s| s.size() > 0)
        .unwrap_or(false);
    if has_owners {
        adopted_sync(scope, global, state);
    }
}

fn validate_adopted_sheet(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    item: Local<'_, v8::Value>,
) -> bool {
    let css_ctor = get_prop(scope, global, "CSSStyleSheet")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let ok = css_ctor
        .and_then(|c| item.instance_of(scope, c))
        .unwrap_or(false);
    if !ok {
        let cname = get_prop(scope, owner, "constructor")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    let Ok(sh_obj) = Local::<v8::Object>::try_from(item) else {
        return false;
    };
    if !get_prop(scope, sh_obj, "_constructed").is_some_and(|v| v.boolean_value(scope)) {
        throw_dom_exception(
            scope,
            "Failed to set the 'adoptedStyleSheets' property: Can't adopt non-constructed stylesheets.",
            "NotAllowedError",
        );
        return false;
    }
    let owner_doc =
        if get_prop(scope, owner, "nodeType").and_then(|v| v.int32_value(scope)) == Some(9) {
            Some(owner.into())
        } else {
            get_prop(scope, owner, "ownerDocument").filter(|v| v.is_object() && !v.is_null())
        };
    if let (Some(od), Some(cd)) = (
        owner_doc,
        get_prop(scope, sh_obj, "_ctorDoc").filter(|v| v.is_object() && !v.is_null()),
    ) {
        if !od.strict_equals(cd) {
            throw_dom_exception(
                scope,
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
    if let Some(a) = get_prop(scope, owner, "_adoptedStyleSheets")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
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

pub(super) fn get_or_create_adopted_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    owner: Local<'s, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(p) = get_prop(scope, owner, "_adoptedProxy").filter(|v| v.is_object()) {
        return p;
    }
    let backing = ensure_backing_arr(scope, owner);
    let Some(state) = get_prop(scope, global, "__diting_adoptedState")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return backing.into();
    };
    let handler = v8::Object::new(scope);
    for (trap_name, tag) in [("set", 0i32), ("deleteProperty", 1), ("defineProperty", 2)] {
        let ctx = v8::Array::new(scope, 4);
        ctx.set_index(scope, 0, state.into());
        ctx.set_index(scope, 1, owner.into());
        ctx.set_index(scope, 2, backing.into());
        ctx.set_index(scope, 3, v8::Integer::new(scope, tag).into());
        let f = mk_fn(scope, cb_adopted_proxy_trap, trap_name, 3, ctx.into());
        set_prop(scope, handler, trap_name, f.into());
    }
    if let Some(proxy) = v8::Proxy::new(scope, backing.into(), handler) {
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
    if let Some(owners_set) =
        get_prop(scope, state, "owners").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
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
    }
    adopted_sync_global(scope, global, state);
}

pub(super) unsafe extern "C" fn cb_adopted_proxy_trap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(state), Some(owner), Some(backing)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 2)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
    ) else {
        return;
    };
    let tag = ctx
        .get_index(scope, 3)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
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
                    return;
                };
                let old_len = backing.length();
                if new_len > old_len {
                    throw_type_error(scope, "Cannot increase length of ObservableArray.");
                    return;
                }
                let prev_items = adopted_owner_sheets(scope, owner);
                let lk = v8_str(scope, "length");
                let lv = v8::Integer::new_from_unsigned(scope, new_len);
                let _ = backing.set(scope, lk.into(), lv.into());
                adopted_resync_proxy_owner(scope, global, state, owner, &prev_items);
                rv.set_bool(true);
                return;
            }
            if let Some(idx) = parse_array_index(&prop_s) {
                if idx > backing.length() {
                    throw_type_error(scope, "Invalid index for ObservableArray.");
                    return;
                }
                if !validate_adopted_sheet(scope, global, owner, val) {
                    return;
                }
                let prev_items = adopted_owner_sheets(scope, owner);
                let k = v8_str(scope, &prop_s);
                let _ = backing.create_data_property(scope, k.into(), val);
                adopted_resync_proxy_owner(scope, global, state, owner, &prev_items);
                rv.set_bool(true);
                return;
            }
            if let Some(refl) = get_prop(scope, global, "Reflect")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(r) = call_method(scope, refl, "set", &[backing.into(), prop, val]) {
                    rv.set(r);
                    return;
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
                return;
            }
            if let Some(refl) = get_prop(scope, global, "Reflect")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(r) = call_method(scope, refl, "deleteProperty", &[backing.into(), prop])
                {
                    rv.set(r);
                    return;
                }
            }
            rv.set_bool(false);
        }
        _ => {
            let desc = args.get(2);
            if prop_s == "length" || parse_array_index(&prop_s).is_some() {
                if let Ok(do_obj) = Local::<v8::Object>::try_from(desc) {
                    let gk = v8_str(scope, "get");
                    let sk = v8_str(scope, "set");
                    if do_obj.has(scope, gk.into()).unwrap_or(false)
                        || do_obj.has(scope, sk.into()).unwrap_or(false)
                    {
                        throw_type_error(scope, "ObservableArray index cannot be an accessor.");
                        return;
                    }
                    if let Some(idx) = parse_array_index(&prop_s) {
                        if idx > backing.length() {
                            rv.set_bool(false);
                            return;
                        }
                        let val = get_prop(scope, do_obj, "value")
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        if !validate_adopted_sheet(scope, global, owner, val) {
                            return;
                        }
                        let prev_items = adopted_owner_sheets(scope, owner);
                        let k = v8_str(scope, &prop_s);
                        let _ = backing.create_data_property(scope, k.into(), val);
                        adopted_resync_proxy_owner(scope, global, state, owner, &prev_items);
                        rv.set_bool(true);
                        return;
                    }
                }
            }
            if let Some(refl) = get_prop(scope, global, "Reflect")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(r) =
                    call_method(scope, refl, "defineProperty", &[backing.into(), prop, desc])
                {
                    rv.set(r);
                    return;
                }
            }
            rv.set_bool(false);
        }
    }
}

pub(super) unsafe extern "C" fn cb_adopted_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let Ok(owner) = Local::<v8::Object>::try_from(args.get(0)) else {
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

    if let Some(owners_set) =
        get_prop(scope, state, "owners").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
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
                get_prop(scope, state, "activeShadowSheets")
                    .and_then(|v| Local::<v8::Set>::try_from(v).ok()),
                get_prop(scope, state, "emittedHostTokens")
                    .and_then(|v| Local::<v8::Set>::try_from(v).ok()),
            ) {
                let prev_has_host = prev_items.iter().any(|item| {
                    let Ok(sh) = Local::<v8::Object>::try_from(*item) else {
                        return false;
                    };
                    if get_prop(scope, sh, "disabled")
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false)
                    {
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
                    let Ok(sh) = Local::<v8::Object>::try_from(*item) else {
                        continue;
                    };
                    if get_prop(scope, sh, "disabled")
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    let sheet_info = adopted_analyze_sheet(scope, state, sh);
                    let host_lines_len = get_prop(scope, sheet_info, "shadowHostLines")
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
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
                        if let Some(lines) = get_prop(scope, sheet_info, "shadowHostLines")
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        {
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
                        if let Ok(sh) = Local::<v8::Object>::try_from(*item) {
                            if !get_prop(scope, sh, "disabled")
                                .map(|v| v.boolean_value(scope))
                                .unwrap_or(false)
                            {
                                let _ = active_set.add(scope, sh.into());
                            }
                        }
                    }
                    if !new_host_lines.is_empty() {
                        for tok_v in new_host_tokens {
                            let _ = emitted_tokens.add(scope, tok_v);
                        }
                        let mut next_text = get_prop(scope, state, "lastText")
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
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
                        let tv = v8_str(scope, &next_text);
                        set_prop(scope, state, "lastText", tv.into());
                        v8::tc_scope!(let tc, scope);
                        let c = v8_str(tc, "ext_sheet_put");
                        let k = v8_str(tc, "\0adopted");
                        let _ =
                            call_global(tc, global, "_domRaw", &[c.into(), k.into(), tv.into()]);
                        if tc.has_caught() {
                            tc.reset();
                        }
                    }
                    ReturnValue::from_function_callback_info(info).set(list);
                    return;
                }
            }
        } else {
            let touches_host_rules = prev_items.iter().chain(items.iter()).any(|item| {
                let Ok(sh) = Local::<v8::Object>::try_from(*item) else {
                    return false;
                };
                let info = adopted_analyze_sheet(scope, state, sh);
                get_prop(scope, info, "token")
                    .filter(|v| v.is_string())
                    .is_some_and(|v| !v.to_rust_string_lossy(scope).is_empty())
            });
            if !touches_host_rules {
                if let Some(active_set) = get_prop(scope, state, "activeShadowSheets")
                    .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                {
                    for item in &items {
                        if let Ok(sh) = Local::<v8::Object>::try_from(*item) {
                            if !get_prop(scope, sh, "disabled")
                                .map(|v| v.boolean_value(scope))
                                .unwrap_or(false)
                            {
                                let _ = active_set.add(scope, sh.into());
                            }
                        }
                    }
                }
                ReturnValue::from_function_callback_info(info).set(list);
                return;
            }
        }
        adopted_sync_global(scope, global, state);
        ReturnValue::from_function_callback_info(info).set(list);
        return;
    }

    if is_prefix && !items.is_empty() && prev_len == 0 {
        if let Some(active_set) = get_prop(scope, state, "activeDocSheets")
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        {
            let mut all_known = true;
            for item in &items {
                if let Ok(sh) = Local::<v8::Object>::try_from(*item) {
                    let dis = get_prop(scope, sh, "disabled")
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                    if !dis && !active_set.has(scope, sh.into()).unwrap_or(false) {
                        all_known = false;
                        break;
                    }
                }
            }
            if all_known {
                ReturnValue::from_function_callback_info(info).set(list);
                return;
            }
        }
    }
    adopted_sync_global(scope, global, state);
    ReturnValue::from_function_callback_info(info).set(list);
}

fn adopted_sheet_is_active(
    scope: &mut v8::PinScope<'_, '_>,
    state: Local<'_, v8::Object>,
    sheet: Local<'_, v8::Object>,
) -> bool {
    get_prop(scope, state, "activeDocSheets")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .and_then(|s| s.has(scope, sheet.into()))
        .unwrap_or(false)
        || get_prop(scope, state, "activeShadowSheets")
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
            .and_then(|s| s.has(scope, sheet.into()))
            .unwrap_or(false)
}

pub(super) unsafe extern "C" fn cb_adopted_wrap_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(entry) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let op = get_prop(scope, entry, "op")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if !super::css_rules_sheet_d1m::check_css_sheet_arity(scope, &mut rv, args.length(), op) {
        return;
    }
    let Some(orig) =
        get_prop(scope, entry, "orig").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(state) =
        get_prop(scope, entry, "state").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let gen_before = get_prop(scope, state, "resyncGen")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let this = args.this();
    let Some(res) = super::finalize_ladders::call_forwarded(scope, orig, this.into(), &args) else {
        return;
    };
    let gen_after = get_prop(scope, state, "resyncGen")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    // If `orig` already invoked `_cssomChanged -> __adoptedResync(this)`, skip
    // duplicating the sheet resync pass.
    if gen_after == gen_before {
        adopted_resync_single_sheet(scope, global, state, this);
    }
    rv.set(res);
}

/// `ShadowRoot.prototype.styleSheets`: returns a `StyleSheetList` containing
/// only `<style>` / `<link rel="stylesheet">` sheets inside the shadow tree,
/// strictly EXCLUDING `adoptedStyleSheets`.
pub(super) unsafe extern "C" fn cb_shadow_stylesheets_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let sheets = v8::Array::new(scope, 0);
    let mut idx = 0u32;
    let qsel = v8_str(scope, "style, link");
    if let Some(list) = call_method(scope, this, "querySelectorAll", &[qsel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = get_prop(scope, list, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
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
    ReturnValue::from_function_callback_info(info).set(out);
}

pub fn install_adopted_sheets(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(sheet_cache) = new_wm(scope, global) else {
        return;
    };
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
    set_prop(scope, state, "hostSeq", zero.into());
    set_prop(scope, state, "hostGroupTokens", host_tokens.into());
    set_prop(scope, state, "sheetCache", sheet_cache.into());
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
    install_hidden_val(scope, global, "__diting_adoptedState", state.into());

    if let Some(cs_proto) = get_prop(scope, global, "CSSStyleSheet")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for (name, op) in [
            ("insertRule", 0),
            ("deleteRule", 1),
            ("replace", 2),
            ("replaceSync", 3),
            ("addRule", -1),
            ("removeRule", -1),
        ] {
            let Some(orig) = get_prop(scope, cs_proto, name)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                continue;
            };
            let entry = v8::Object::new(scope);
            set_prop(scope, entry, "orig", orig.into());
            set_prop(scope, entry, "state", state.into());
            set_prop(scope, entry, "op", v8::Integer::new(scope, op).into());
            let eslot = alloc_patch_slot(scope, global, entry.into());
            let ev: Local<v8::Value> = v8::Integer::new(scope, eslot).into();
            let wrapped = mk_fn(scope, cb_adopted_wrap_method, name, 0, ev);
            let k = v8_str(scope, name);
            let mut d = v8::PropertyDescriptor::new_from_value_writable(wrapped.into(), true);
            d.set_configurable(true);
            let _ = cs_proto.define_property(scope, k.into(), &d);
            let _ = call_global(scope, global, "_markNative", &[wrapped.into()]);
            if op >= 0 {
                super::finalize_ladders::mark_self_arity(
                    scope,
                    wrapped,
                    "CSSStyleSheet",
                    name,
                    1,
                    op == 2,
                );
            }
        }
    }

    if let Some(sr_proto) = get_prop(scope, global, "ShadowRoot")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    super::htmlelem_form_iframe_d2::extra::install_wave4_form_and_scroll_patches(scope, global);
}

pub(super) fn is_text_entry_element(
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

pub(super) unsafe extern "C" fn cb_elem_focus_hook(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let Some(orig) = super::tail_dom_canvas::read_patch_slot(scope, global, slot)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let mut argv = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        argv.push(args.get(i));
    }
    let _ = orig.call(scope, this.into(), &argv);
}

pub(super) unsafe extern "C" fn cb_elem_blur_hook(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let Some(orig) = super::tail_dom_canvas::read_patch_slot(scope, global, slot)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if orig.call(scope, this.into(), &[]).is_none() {
        return;
    }
    let still_active = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "activeElement"))
        .is_some_and(|ae| ae.strict_equals(this.into()));
    if !still_active {
        let neg1 = v8::Integer::new(scope, -1);
        let fl = v8::Boolean::new(scope, false);
        let _ = super::cssom_sheets_d1h::call_dom_state_op(
            scope,
            global,
            "op_set_focus_visible",
            &[neg1.into(), fl.into(), fl.into(), neg1.into()],
        );
    }
}
