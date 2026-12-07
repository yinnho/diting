//! Phase D1h (part 2): Constructable `adoptedStyleSheets` (`Document` & `ShadowRoot`).
//!
//! Split out of `cssom_sheets_d1h.rs` to keep both modules well below the
//! 1,500-line module cap.

use std::collections::HashSet;
use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{
    call_global, call_method, collect_iterable, get_prop, set_prop, v8_str,
};
use super::convert::throw_type_error;
use super::cssom_sheets_d1h::read_slot_obj;
use super::dom_wrap_sel_d1h::mk_fn;
use super::finalize_window::{wm_get, wm_set};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm};

/// Match JS regex `/:host(?![\w(-])/g` without regex engine overhead.
fn contains_bare_host(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 5 <= bytes.len() {
        if &bytes[i..i + 5] == b":host" {
            let next = bytes.get(i + 5).copied();
            let blocked = matches!(
                next,
                Some(b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'(' | b'-')
            );
            if !blocked {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn replace_bare_host(s: &str, replacement: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        if i + 5 <= bytes.len() && &bytes[i..i + 5] == b":host" {
            let next = bytes.get(i + 5).copied();
            let blocked = matches!(
                next,
                Some(b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'(' | b'-')
            );
            if !blocked {
                out.push_str(replacement);
                i += 5;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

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
            let t = get_prop(scope, r, "cssText")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if t.is_empty() {
                continue;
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
    let info = v8::Object::new(scope);
    let tv = v8_str(scope, &token);
    set_prop(scope, info, "token", tv.into());
    set_prop(scope, info, "docLines", doc_lines.into());
    set_prop(scope, info, "shadowHostLines", shadow_host_arr.into());
    set_prop(scope, info, "shadowScopedLines", shadow_scoped_arr.into());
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
            let tv = v8_str(scope, &s_text);
            let _ = last_shadow_map.set(scope, hk.into(), tv.into());
        }
        v8::tc_scope!(let tc, scope);
        let c = v8_str(tc, "ext_sheet_put");
        let k = v8_str(tc, &format!("\0adopted_shadow:{hnid}"));
        let tv_tc = v8_str(tc, &s_text);
        let _ = call_global(tc, global, "_domRaw", &[c.into(), k.into(), tv_tc.into()]);
        if tc.has_caught() {
            tc.reset();
        }
    }
}

fn adopted_sync(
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
    let mut emitted: Vec<String> = Vec::new();
    let mut shadow_by_host: Vec<(u32, Vec<String>)> = Vec::new();

    for oi in 0..owners_arr.length() {
        let Some(owner) = owners_arr
            .get_index(scope, oi)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let shadow_host = adopted_is_shadow(scope, owner);
        let is_shadow = shadow_host.is_some();
        let host_nid = shadow_host
            .and_then(|h| get_prop(scope, h, "_nid"))
            .and_then(|v| v.uint32_value(scope));
        let mut sheets: Vec<Local<v8::Value>> = Vec::new();
        if let Some(arr) = get_prop(scope, owner, "_adoptedStyleSheets")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            for i in 0..arr.length() {
                if let Some(sv) = arr.get_index(scope, i) {
                    sheets.push(sv);
                }
            }
        }
        if is_shadow {
            adopted_update_owner_host_attr(scope, state, owner, &sheets);
        }
        let active_set = if is_shadow { next_shadow } else { next_doc };
        let mut scoped_lines_for_owner: Vec<String> = Vec::new();
        for sv in &sheets {
            let Ok(sheet) = Local::<v8::Object>::try_from(*sv) else {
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
            let doc_or_host_field = if is_shadow {
                "shadowHostLines"
            } else {
                "docLines"
            };
            if let Some(lines) = get_prop(scope, info, doc_or_host_field)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if is_shadow && lines.length() > 0 {
                    if let Some(tok_v) = get_prop(scope, info, "token").filter(|v| v.is_string()) {
                        let _ = next_host_tokens.add(scope, tok_v);
                    }
                }
                for li in 0..lines.length() {
                    if let Some(lv) = lines.get_index(scope, li) {
                        emitted.push(lv.to_rust_string_lossy(scope));
                    }
                }
            }
            if is_shadow {
                if let Some(lines) = get_prop(scope, info, "shadowScopedLines")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    for li in 0..lines.length() {
                        if let Some(lv) = lines.get_index(scope, li) {
                            scoped_lines_for_owner.push(lv.to_rust_string_lossy(scope));
                        }
                    }
                }
            }
        }
        if let Some(hnid) = host_nid {
            shadow_by_host.push((hnid, scoped_lines_for_owner));
        }
    }
    set_prop(scope, state, "activeDocSheets", next_doc.into());
    set_prop(scope, state, "activeShadowSheets", next_shadow.into());
    set_prop(scope, state, "emittedHostTokens", next_host_tokens.into());

    if let Some(last_shadow_map) =
        get_prop(scope, state, "lastShadowByHost").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let mut active_hosts: HashSet<u32> = HashSet::with_capacity(shadow_by_host.len());
        for (hnid, lines) in shadow_by_host {
            active_hosts.insert(hnid);
            adopted_put_shadow_host_scoped(scope, global, last_shadow_map, hnid, lines);
        }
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
            adopted_put_shadow_host_scoped(scope, global, last_shadow_map, hnid, Vec::new());
        }
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut dedup: Vec<String> = Vec::new();
    for line in emitted.into_iter().rev() {
        if seen.insert(line.clone()) {
            dedup.push(line);
        }
    }
    dedup.reverse();
    let text = if dedup.is_empty() {
        String::new()
    } else {
        format!("{}\n", dedup.join("\n"))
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
    if args.length() >= 1 {
        if let Ok(sh) = Local::<v8::Object>::try_from(args.get(0)) {
            if let Some(cache) = get_prop(scope, state, "sheetCache")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, cache, "delete", &[sh.into()]);
            }
            let disabled = get_prop(scope, sh, "disabled")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if disabled && !adopted_sheet_is_active(scope, state, sh) {
                return;
            }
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
    let css_ctor = get_prop(scope, global, "CSSStyleSheet")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    for item in &items {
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
            return;
        }
    }

    let prev_items: Vec<Local<v8::Value>> = get_prop(scope, owner, "_adoptedStyleSheets")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .map(|a| {
            let mut v = Vec::with_capacity(a.length() as usize);
            for i in 0..a.length() {
                if let Some(el) = a.get_index(scope, i) {
                    v.push(el);
                }
            }
            v
        })
        .unwrap_or_default();
    let prev_len = prev_items.len() as u32;
    let is_prefix = prev_items.len() <= items.len()
        && prev_items
            .iter()
            .zip(items.iter())
            .all(|(a, b)| a.strict_equals(*b));
    let list = v8::Array::new(scope, items.len() as i32);
    for (i, item) in items.iter().enumerate() {
        list.set_index(scope, i as u32, *item);
    }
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
    set_prop(scope, owner, "_adoptedStyleSheets", list.into());

    // O(1) incremental fast path for additive shadow/document adoptions:
    // - Shadow roots: mounting a new root (`prev_len == 0`) or appending to an
    //   existing root (`is_prefix`) avoids scanning all other owners when we
    //   only need to update this host's attr + `\0adopted_shadow:{hnid}` and
    //   optionally append brand-new `:host` rules to `\0adopted`.
    // - Document: adding already-active sheets on initial set stays O(1).
    if is_prefix && !items.is_empty() {
        if let Some(host) = host_opt {
            if let (Some(active_set), Some(emitted_tokens)) = (
                get_prop(scope, state, "activeShadowSheets")
                    .and_then(|v| Local::<v8::Set>::try_from(v).ok()),
                get_prop(scope, state, "emittedHostTokens")
                    .and_then(|v| Local::<v8::Set>::try_from(v).ok()),
            ) {
                let mut can_fast = true;
                let mut new_host_lines: Vec<String> = Vec::new();
                let mut new_host_tokens: Vec<Local<v8::Value>> = Vec::new();
                let mut seen_new_tokens: HashSet<String> = HashSet::new();
                for (idx, item) in items.iter().enumerate() {
                    let Ok(sh) = Local::<v8::Object>::try_from(*item) else {
                        continue;
                    };
                    if get_prop(scope, sh, "disabled")
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    let is_newly_added = idx >= prev_items.len();
                    if !is_newly_added {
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
                        // When appending onto a non-empty root (`prev_len > 0`),
                        // an already-emitted `:host` rule might appear earlier
                        // than `prev_items`'s `:host` rules in `\0adopted`, so
                        // fall back to full sync to preserve cascade order.
                        if prev_len > 0 {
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
                    adopted_update_owner_host_attr(scope, state, owner, &items);
                    if let (Some(hnid), Some(last_shadow_map)) = (
                        get_prop(scope, host, "_nid").and_then(|v| v.uint32_value(scope)),
                        get_prop(scope, state, "lastShadowByHost")
                            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
                    ) {
                        let mut scoped_lines = Vec::new();
                        for item in &items {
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
                            if let Some(lines) = get_prop(scope, sheet_info, "shadowScopedLines")
                                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                            {
                                for li in 0..lines.length() {
                                    if let Some(lv) = lines.get_index(scope, li) {
                                        scoped_lines.push(lv.to_rust_string_lossy(scope));
                                    }
                                }
                            }
                        }
                        adopted_put_shadow_host_scoped(
                            scope,
                            global,
                            last_shadow_map,
                            hnid,
                            scoped_lines,
                        );
                    }
                    ReturnValue::from_function_callback_info(info).set(list.into());
                    return;
                }
            }
        } else if prev_len == 0 {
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
                    ReturnValue::from_function_callback_info(info).set(list.into());
                    return;
                }
            }
        }
    }
    adopted_sync(scope, global, state);
    ReturnValue::from_function_callback_info(info).set(list.into());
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
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(entry) = read_slot_obj(scope, global, slot) else {
        return;
    };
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
    let mut call_args: Vec<Local<v8::Value>> = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        call_args.push(args.get(i));
    }
    let this = args.this();
    let Some(res) = orig.call(scope, this.into(), &call_args) else {
        return;
    };
    if let Some(cache) =
        get_prop(scope, state, "sheetCache").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, cache, "delete", &[this.into()]);
    }
    if adopted_sheet_is_active(scope, state, this) {
        adopted_sync(scope, global, state);
    }
    ReturnValue::from_function_callback_info(info).set(res);
}

pub fn install_adopted_sheets(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(sheet_cache) = new_wm(scope, global) else {
        return;
    };
    let state = v8::Object::new(scope);
    let owners = v8::Set::new(scope);
    let host_tokens = v8::Map::new(scope);
    let active_doc = v8::Set::new(scope);
    let active_shadow = v8::Set::new(scope);
    let emitted_host_tokens = v8::Set::new(scope);
    let last_shadow_by_host = v8::Map::new(scope);
    let zero = v8::Integer::new(scope, 0);
    let empty = v8_str(scope, "");
    set_prop(scope, state, "owners", owners.into());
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

    if let Some(cs_proto) = get_prop(scope, global, "CSSStyleSheet")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for name in [
            "insertRule",
            "deleteRule",
            "replace",
            "replaceSync",
            "addRule",
            "removeRule",
        ] {
            let Some(orig) = get_prop(scope, cs_proto, name)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                continue;
            };
            let entry = v8::Object::new(scope);
            set_prop(scope, entry, "orig", orig.into());
            set_prop(scope, entry, "state", state.into());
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
}
