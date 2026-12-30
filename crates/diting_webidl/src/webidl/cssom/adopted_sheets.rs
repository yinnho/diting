//! Constructable `adoptedStyleSheets` (`Document` & `ShadowRoot`).
//!
//! Split out of `cssom_sheets_d1h.rs` to keep both modules well below the
//! 1,500-line module cap.

use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_map, as_obj, as_set, idx_arr, idx_f64, idx_i32, idx_obj, idx_u32, istr,
    priv_delete, priv_get_arr, priv_get_obj, priv_set, prop_fn, prop_i32, prop_map, prop_obj,
    prop_set, prop_str, prop_u32, set_prop_i32, set_prop_str, webidl_cb,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use v8::{self, Local};

use super::css_rules_parse::{contains_bare_host, parse_array_index, replace_bare_host};
use super::cssom_sheets::read_slot_obj;
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::dom::dom_wrap_sel::{def_acc_data, mk_fn};
use crate::webidl::fetch::blob_form::{
    call_global, call_method, collect_iterable, get_prop, set_prop, v8_str,
};
use crate::webidl::window::tail_dom_canvas::{alloc_patch_slot, read_patch_slot};

const PRIV_ADOPTED_SHEET_CACHE: &[u8] = b"diting:adopted_sheet_cache";
const PRIV_ADOPTED_PACK: &[u8] = b"diting#adoptedPack";
const PACK_OWNERS: (u32, &str) = (0, "owners");
const PACK_SHEET_OWNERS: (u32, &str) = (1, "sheetOwners");
const PACK_HOST_TOKENS: (u32, &str) = (2, "hostGroupTokens");
const PACK_ACTIVE_DOC: (u32, &str) = (3, "activeDocSheets");
const PACK_ACTIVE_SHADOW: (u32, &str) = (4, "activeShadowSheets");
const PACK_EMITTED_HOST_TOKENS: (u32, &str) = (5, "emittedHostTokens");
const PACK_LAST_SHADOW_BY_HOST: (u32, &str) = (6, "lastShadowByHost");
const PACK_ORIG_ARR_ITER: u32 = 7;

static NEXT_SHEET_ANALYSIS_ID: AtomicU64 = AtomicU64::new(1);
type AnalyzedRef = (u64, Rc<AnalyzedSheet>);

struct AnalyzedSheet {
    token: String,
    doc_lines: Vec<String>,
    shadow_host_lines: Vec<String>,
    shadow_scoped_lines: Vec<String>,
    shadow_scoped_text: String,
}

#[derive(Default)]
struct MergedShadowEntry {
    host_attr: String,
    scoped_text: String,
    has_any_host_rules: bool,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum MergedKey {
    Small(u8, [u64; 4]),
    Large(Vec<u64>),
}

thread_local! {
    static ANALYZED_SHEET_CACHE: RefCell<HashMap<u64, Rc<AnalyzedSheet>>> = RefCell::new(HashMap::new());
    static MERGED_SHADOW_CACHE: RefCell<HashMap<MergedKey, Rc<MergedShadowEntry>>> = RefCell::new(HashMap::new());
}

#[inline]
fn fast_prop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let k = istr(scope, name);
    obj.get(scope, k.into())
}

#[inline]
fn fast_bool(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, name: &[u8]) -> bool {
    fast_prop(scope, obj, name).is_some_and(|v| v.boolean_value(scope))
}

#[inline]
fn fast_i32(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<i32> {
    fast_prop(scope, obj, name).and_then(|v| v.int32_value(scope))
}

#[inline]
fn fast_nid_u32(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> Option<u32> {
    crate::dom_wrapper::dom_node_nid_and_brand_fast(obj)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, obj))
        .and_then(|n| u32::try_from(n).ok())
}

#[inline]
fn epoch_seq(scope: &mut v8::PinScope<'_, '_>, state: Local<'_, v8::Object>) -> (i32, i32) {
    (
        fast_i32(scope, state, b"cacheEpoch").unwrap_or(0),
        fast_i32(scope, state, b"hostSeq").unwrap_or(0),
    )
}

#[inline]
fn pack_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'_, v8::Object>,
    pack: Option<Local<'_, v8::Array>>,
    slot: (u32, &str),
) -> Option<Local<'s, v8::Set>> {
    pack.and_then(|p| p.get_index(scope, slot.0))
        .and_then(as_set)
        .or_else(|| prop_set(scope, state, slot.1))
}

#[inline]
fn pack_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'_, v8::Object>,
    pack: Option<Local<'_, v8::Array>>,
    slot: (u32, &str),
) -> Option<Local<'s, v8::Map>> {
    pack.and_then(|p| p.get_index(scope, slot.0))
        .and_then(as_map)
        .or_else(|| prop_map(scope, state, slot.1))
}

fn dedup_rev_join<'a>(rev_lines: impl Iterator<Item = &'a str>) -> String {
    let mut seen: HashSet<&'a str> = HashSet::new();
    let mut out: Vec<&'a str> = Vec::new();
    for line in rev_lines {
        if seen.insert(line) {
            out.push(line);
        }
    }
    if out.is_empty() {
        return String::new();
    }
    out.reverse();
    format!("{}\n", out.join("\n"))
}

fn arr_set_data(
    scope: &mut v8::PinScope<'_, '_>,
    arr: Local<'_, v8::Array>,
    idx: u32,
    val: Local<'_, v8::Value>,
) {
    const DIGITS: [&[u8]; 8] = [b"0", b"1", b"2", b"3", b"4", b"5", b"6", b"7"];
    let k = DIGITS
        .get(idx as usize)
        .map(|b| istr(scope, b))
        .unwrap_or_else(|| v8_str(scope, &idx.to_string()));
    let _ = arr.create_data_property(scope, k.into(), val);
}

fn adopted_cache_get_rust(
    scope: &mut v8::PinScope<'_, '_>,
    epoch: i32,
    host_seq: i32,
    sheet: Local<'_, v8::Object>,
) -> Option<AnalyzedRef> {
    let pair = priv_get_arr(scope, sheet, PRIV_ADOPTED_SHEET_CACHE)?;
    if idx_i32(scope, pair, 0)? != epoch {
        return None;
    }
    let id = idx_f64(scope, pair, 1)? as u64;
    let entry = ANALYZED_SHEET_CACHE.with(|c| c.borrow().get(&id).cloned())?;
    if !entry.token.is_empty() && host_seq == 0 {
        return None;
    }
    Some((id, entry))
}

fn adopted_cache_set_rust(
    scope: &mut v8::PinScope<'_, '_>,
    epoch: i32,
    sheet: Local<'_, v8::Object>,
    analysis: AnalyzedSheet,
) -> AnalyzedRef {
    let id = NEXT_SHEET_ANALYSIS_ID.fetch_add(1, Ordering::Relaxed);
    let rc = Rc::new(analysis);
    ANALYZED_SHEET_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        if map.len() >= 256 {
            map.clear();
        }
        map.insert(id, Rc::clone(&rc));
    });
    let pair = v8::Array::new_with_elements(
        scope,
        &[
            v8::Integer::new(scope, epoch).into(),
            v8::Number::new(scope, id as f64).into(),
        ],
    );
    priv_set(scope, sheet, PRIV_ADOPTED_SHEET_CACHE, pair.into());
    (id, rc)
}

fn adopted_token_for_host_rules(
    scope: &mut v8::PinScope<'_, '_>,
    state: Local<'_, v8::Object>,
    pack: Option<Local<'_, v8::Array>>,
    host_key: &str,
) -> String {
    let Some(map) = pack_map(scope, state, pack, PACK_HOST_TOKENS) else {
        return String::new();
    };
    let hk = v8_str(scope, host_key);
    if let Some(s) = map
        .get(scope, hk.into())
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
    {
        return s;
    }
    let next_seq = fast_i32(scope, state, b"hostSeq").unwrap_or(0) + 1;
    set_prop_i32(scope, state, "hostSeq", next_seq);
    let tok = format!("s{next_seq}");
    let tv = istr(scope, tok.as_bytes());
    let _ = map.set(scope, hk.into(), tv.into());
    tok
}

fn adopted_analyze_sheet(
    scope: &mut v8::PinScope<'_, '_>,
    state: Local<'_, v8::Object>,
    pack: Option<Local<'_, v8::Array>>,
    sheet: Local<'_, v8::Object>,
    epoch: i32,
    host_seq: i32,
) -> AnalyzedRef {
    if let Some(hit) = adopted_cache_get_rust(scope, epoch, host_seq, sheet) {
        return hit;
    }
    let base_url_opt = fast_bool(scope, sheet, b"_constructed")
        .then(|| prop_str(scope, sheet, "_baseURL").filter(|s| !s.is_empty()))
        .flatten();
    let global = scope.get_current_context().global(scope);
    let (mut rule_texts, mut host_parts) = (Vec::new(), Vec::new());
    if let Some(rules) = fast_prop(scope, sheet, b"_rules").and_then(as_arr) {
        for i in 0..rules.length() {
            let Some(r) = idx_obj(scope, rules, i) else {
                continue;
            };
            let mut t = fast_prop(scope, r, b"cssText")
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
    let token = if host_parts.is_empty() {
        String::new()
    } else {
        adopted_token_for_host_rules(scope, state, pack, &host_parts.join("\n"))
    };
    let scope_sel = if token.is_empty() {
        String::new()
    } else {
        format!("[data-diting-css-host~=\"{token}\"]")
    };
    let (mut host_only_lines, mut shadow_scoped_lines) = (Vec::new(), Vec::new());
    for t in &rule_texts {
        if contains_bare_host(t) {
            if !scope_sel.is_empty() {
                host_only_lines.push(replace_bare_host(t, &scope_sel));
            }
        } else {
            shadow_scoped_lines.push(t.clone());
        }
    }
    let shadow_scoped_text = dedup_rev_join(shadow_scoped_lines.iter().rev().map(String::as_str));
    let info = AnalyzedSheet {
        token,
        doc_lines: rule_texts,
        shadow_host_lines: host_only_lines,
        shadow_scoped_lines,
        shadow_scoped_text,
    };
    adopted_cache_set_rust(scope, epoch, sheet, info)
}

fn adopted_merged_shadow(analyzed: &[Option<AnalyzedRef>]) -> Rc<MergedShadowEntry> {
    let count = analyzed.iter().flatten().count();
    if count == 0 {
        return Rc::new(MergedShadowEntry::default());
    }
    let key = if count <= 4 {
        let mut small = [0u64; 4];
        for (i, (id, _)) in analyzed.iter().flatten().enumerate() {
            small[i] = *id;
        }
        MergedKey::Small(count as u8, small)
    } else {
        MergedKey::Large(analyzed.iter().flatten().map(|(id, _)| *id).collect())
    };
    if let Some(hit) = MERGED_SHADOW_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return hit;
    }
    let (mut tokens, mut seen_tok, mut non_empty, mut single_scoped) =
        (Vec::new(), HashSet::new(), 0usize, "");
    for (_, info) in analyzed.iter().flatten() {
        if !info.token.is_empty() && seen_tok.insert(info.token.as_str()) {
            tokens.push(info.token.as_str());
        }
        if !info.shadow_scoped_text.is_empty() {
            non_empty += 1;
            single_scoped = info.shadow_scoped_text.as_str();
        }
    }
    let scoped_text = match non_empty {
        0 => String::new(),
        1 => single_scoped.to_string(),
        _ => dedup_rev_join(
            analyzed
                .iter()
                .rev()
                .flatten()
                .flat_map(|(_, i)| i.shadow_scoped_lines.iter().rev().map(String::as_str)),
        ),
    };
    let rc = Rc::new(MergedShadowEntry {
        has_any_host_rules: !tokens.is_empty(),
        host_attr: tokens.join(" "),
        scoped_text,
    });
    MERGED_SHADOW_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        if map.len() >= 128 {
            map.clear();
        }
        map.insert(key, Rc::clone(&rc));
    });
    rc
}

fn dom_sync_host_attr(
    c: &crate::dom_core::DomCore,
    dom: &diting_dom::DomTree,
    h: &dyn crate::layout_host::LayoutStyleHost,
    hnid: u32,
    next: &str,
) -> bool {
    let id = diting_dom::NodeId::new(hnid);
    let same = dom
        .with_node(id, |n| {
            matches!(&n.data, diting_dom::NodeData::Element { attrs, .. } if {
                let cur = attrs.iter().find(|a| a.qualified_name_eq("data-diting-css-host")).map(|a| a.value.as_str());
                (next.is_empty() && cur.is_none()) || cur == Some(next)
            })
        })
        .unwrap_or(false);
    if same {
        false
    } else if !next.is_empty() {
        c.set_attribute(dom, Some(h), hnid as i32, "data-diting-css-host", next, "")
            .mo
    } else {
        c.remove_attribute(dom, Some(h), hnid as i32, "data-diting-css-host", false, "")
            .mo
    }
}

fn adopted_set_host_attr_str(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    host: Local<'_, v8::Object>,
    hnid_opt: Option<u32>,
    next: &str,
) {
    if let Some(hnid) = hnid_opt
        && let Some(mo_needed) = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, h| {
            dom_sync_host_attr(c, dom, h, hnid, next)
        })
    {
        if mo_needed {
            let _ = call_global(scope, global, "__moArm", &[]);
        }
        return;
    }
    v8::tc_scope!(let tc, scope);
    let ak = istr(tc, b"data-diting-css-host");
    if !next.is_empty() {
        let nv = v8_str(tc, next);
        let _ = call_method(tc, host, "setAttribute", &[ak.into(), nv.into()]);
    } else {
        let _ = call_method(tc, host, "removeAttribute", &[ak.into()]);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

fn adopted_iframe_root_nid(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
) -> Option<u32> {
    let root = fast_prop(scope, owner, b"_root").and_then(as_obj)?;
    fast_bool(scope, root, b"_isIframeDocRoot")
        .then(|| fast_nid_u32(scope, root))
        .flatten()
}

fn adopted_sync_owner_iframe<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'s, v8::Object>,
    pack: Option<Local<'s, v8::Array>>,
    root_nid: u32,
    items: &[Local<'s, v8::Value>],
) {
    let (epoch, host_seq) = epoch_seq(scope, state);
    let mut lines: Vec<String> = Vec::new();
    for item in items {
        if let Some(sh) = as_obj(*item).filter(|s| !fast_bool(scope, *s, b"disabled")) {
            lines.extend(
                adopted_analyze_sheet(scope, state, pack, sh, epoch, host_seq)
                    .1
                    .doc_lines
                    .iter()
                    .cloned(),
            );
        }
    }
    let text = if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    };
    crate::document::ext_sheet_put(scope, &format!("\0adopted_iframe:{root_nid}"), &text);
}

fn adopted_is_shadow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some((_, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(owner)
        && (brand & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) == 0
    {
        return None;
    }
    let host = fast_prop(scope, owner, b"_host")
        .or_else(|| fast_prop(scope, owner, b"host"))
        .and_then(as_obj)?;
    if let Some((_, hbrand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(host) {
        return ((hbrand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0).then_some(host);
    }
    (fast_i32(scope, host, b"nodeType") == Some(1)).then_some(host)
}

fn arr_to_vec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'_, v8::Array>,
) -> Vec<Local<'s, v8::Value>> {
    let capped = arr.length().min(65_536);
    let mut out = Vec::with_capacity(capped.min(1_024) as usize);
    for i in 0..capped {
        if let Some(sv) = arr.get_index(scope, i) {
            out.push(sv);
        }
    }
    out
}

fn adopted_owner_sheets<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Value>> {
    fast_prop(scope, owner, b"_adoptedStyleSheets")
        .and_then(as_arr)
        .map(|a| arr_to_vec(scope, a))
        .unwrap_or_default()
}

/// Sync a single shadow root's host attribute and `\0adopted_shadow:{hnid}` in one DOM borrow.
fn adopted_sync_owner_shadow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    state: Local<'s, v8::Object>,
    pack: Option<Local<'s, v8::Array>>,
    host: Local<'s, v8::Object>,
    items: &[Local<'s, v8::Value>],
) -> (Vec<Option<AnalyzedRef>>, Rc<MergedShadowEntry>) {
    let (epoch, host_seq) = epoch_seq(scope, state);
    let analyzed: Vec<_> = items
        .iter()
        .map(|item| {
            as_obj(*item)
                .filter(|sh| !fast_bool(scope, *sh, b"disabled"))
                .map(|sh| adopted_analyze_sheet(scope, state, pack, sh, epoch, host_seq))
        })
        .collect();
    let merged = adopted_merged_shadow(&analyzed);
    let hnid_opt = fast_nid_u32(scope, host);
    if let Some(hnid) = hnid_opt {
        let key = format!("\0adopted_shadow:{hnid}");
        let s_text = merged.scoped_text.as_str();
        let mo = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, h| {
            let mo_needed = dom_sync_host_attr(c, dom, h, hnid, &merged.host_attr);
            let same_ext = c
                .ext_sheets
                .borrow()
                .get(&key)
                .map_or(s_text.is_empty(), |old| old.as_str() == s_text);
            if !same_ext {
                c.bump_mutation_epoch();
                if crate::document::ext_sheet_put_raw(
                    &c.ext_sheets,
                    &c.sheet_link_claims,
                    &key,
                    s_text,
                ) {
                    h.invalidate_layout(true);
                }
            }
            mo_needed
        });
        if let Some(map) = pack_map(scope, state, pack, PACK_LAST_SHADOW_BY_HOST) {
            let hk = v8::Integer::new_from_unsigned(scope, hnid);
            if s_text.is_empty() {
                let _ = map.delete(scope, hk.into());
            } else {
                let _ = map.set(scope, hk.into(), v8::Boolean::new(scope, true).into());
            }
        }
        if let Some(mo_needed) = mo {
            if mo_needed {
                let _ = call_global(scope, global, "__moArm", &[]);
            }
            return (analyzed, merged);
        }
    }
    adopted_set_host_attr_str(scope, global, host, hnid_opt, &merged.host_attr);
    (analyzed, merged)
}

fn adopted_update_sheet_owners<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'s, v8::Object>,
    pack: Option<Local<'s, v8::Array>>,
    owner: Local<'s, v8::Object>,
    prev_items: &[Local<'s, v8::Value>],
    items: &[Local<'s, v8::Value>],
) {
    let Some(map) = pack_map(scope, state, pack, PACK_SHEET_OWNERS) else {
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
/// shadow `:host` rules) and active sheet sets in place.
fn adopted_sync_global(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    pack: Option<Local<'_, v8::Array>>,
) {
    let (Some(owners_set), Some(next_doc), Some(next_shadow), Some(next_host_tokens)) = (
        pack_set(scope, state, pack, PACK_OWNERS),
        pack_set(scope, state, pack, PACK_ACTIVE_DOC),
        pack_set(scope, state, pack, PACK_ACTIVE_SHADOW),
        pack_set(scope, state, pack, PACK_EMITTED_HOST_TOKENS),
    ) else {
        return;
    };
    next_doc.clear();
    next_shadow.clear();
    next_host_tokens.clear();
    let (epoch, host_seq) = epoch_seq(scope, state);
    let owners_arr = owners_set.as_array(scope);
    let mut seen_host_tokens: HashSet<String> = HashSet::new();
    let mut rev_lines: Vec<String> = Vec::new();
    for oi in (0..owners_arr.length()).rev() {
        let Some(owner) = idx_obj(scope, owners_arr, oi) else {
            continue;
        };
        let is_shadow = adopted_is_shadow(scope, owner).is_some();
        if !is_shadow && adopted_iframe_root_nid(scope, owner).is_some() {
            continue;
        }
        let active_set = if is_shadow { next_shadow } else { next_doc };
        for sv in adopted_owner_sheets(scope, owner).into_iter().rev() {
            let Some(sheet) = as_obj(sv).filter(|s| !fast_bool(scope, *s, b"disabled")) else {
                continue;
            };
            let _ = active_set.add(scope, sheet.into());
            let (_, info) = adopted_analyze_sheet(scope, state, pack, sheet, epoch, host_seq);
            if is_shadow {
                if !info.token.is_empty() && seen_host_tokens.insert(info.token.clone()) {
                    let _ = next_host_tokens.add(scope, istr(scope, info.token.as_bytes()).into());
                    rev_lines.extend(info.shadow_host_lines.iter().rev().cloned());
                }
            } else {
                rev_lines.extend(info.doc_lines.iter().rev().cloned());
            }
        }
    }
    let text = dedup_rev_join(rev_lines.iter().map(String::as_str));
    if text != prop_str(scope, state, "lastText").unwrap_or_default() {
        set_prop_str(scope, state, "lastText", &text);
        crate::document::ext_sheet_put(scope, "\0adopted", &text);
    }
}

/// Sync a single owner (shadow host or iframe doc); returns `Some(host_nid)` for
/// shadows, `None` for iframes, or `Err(())` for a main-document owner.
fn adopted_sync_one_owner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    state: Local<'s, v8::Object>,
    pack: Option<Local<'s, v8::Array>>,
    owner: Local<'s, v8::Object>,
) -> Result<Option<u32>, ()> {
    if let Some(host) = adopted_is_shadow(scope, owner) {
        let sheets = adopted_owner_sheets(scope, owner);
        let _ = adopted_sync_owner_shadow(scope, global, state, pack, host, &sheets);
        return Ok(fast_nid_u32(scope, host));
    }
    if let Some(rnid) = adopted_iframe_root_nid(scope, owner) {
        let sheets = adopted_owner_sheets(scope, owner);
        adopted_sync_owner_iframe(scope, state, pack, rnid, &sheets);
        return Ok(None);
    }
    Err(())
}

fn adopted_sync<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    state: Local<'s, v8::Object>,
    pack: Option<Local<'s, v8::Array>>,
) {
    let Some(owners_set) = pack_set(scope, state, pack, PACK_OWNERS) else {
        return;
    };
    let owners_arr = owners_set.as_array(scope);
    let mut active_hosts: HashSet<u32> = HashSet::new();
    for oi in 0..owners_arr.length() {
        if let Some(owner) = idx_obj(scope, owners_arr, oi)
            && let Ok(Some(hnid)) = adopted_sync_one_owner(scope, global, state, pack, owner)
        {
            active_hosts.insert(hnid);
        }
    }
    if let Some(last_shadow_map) = pack_map(scope, state, pack, PACK_LAST_SHADOW_BY_HOST) {
        let entries = last_shadow_map.as_array(scope);
        let mut stale = Vec::new();
        for idx in (0..entries.length()).step_by(2) {
            if let Some(hnid) = idx_u32(scope, entries, idx)
                && !active_hosts.contains(&hnid)
            {
                stale.push(hnid);
            }
        }
        for hnid in stale {
            let hk = v8::Integer::new_from_unsigned(scope, hnid);
            let _ = last_shadow_map.delete(scope, hk.into());
            crate::document::ext_sheet_put(scope, &format!("\0adopted_shadow:{hnid}"), "");
        }
    }
    adopted_sync_global(scope, global, state, pack);
}

fn adopted_resync_single_sheet<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    state: Local<'s, v8::Object>,
    sh: Local<'s, v8::Object>,
) {
    let pack = priv_get_arr(scope, state, PRIV_ADOPTED_PACK);
    let (epoch, host_seq) = epoch_seq(scope, state);
    let prev_had_host = adopted_cache_get_rust(scope, epoch, host_seq, sh)
        .is_some_and(|(_, info)| !info.token.is_empty());
    priv_delete(scope, sh, PRIV_ADOPTED_SHEET_CACHE);
    let Some(owners_set) = pack_map(scope, state, pack, PACK_SHEET_OWNERS)
        .and_then(|m| m.get(scope, sh.into()))
        .and_then(as_set)
        .filter(|s| s.size() > 0)
    else {
        return;
    };
    let disabled = fast_bool(scope, sh, b"disabled");
    let is_active = [PACK_ACTIVE_DOC, PACK_ACTIVE_SHADOW].into_iter().any(|s| {
        pack_set(scope, state, pack, s)
            .and_then(|set| set.has(scope, sh.into()))
            .unwrap_or(false)
    });
    if disabled && !is_active {
        return;
    }
    let new_has_host = !disabled
        && !adopted_analyze_sheet(scope, state, pack, sh, epoch, host_seq)
            .1
            .token
            .is_empty();
    let owners_arr = owners_set.as_array(scope);
    let mut has_doc_owner = false;
    for i in 0..owners_arr.length() {
        if let Some(owner) = idx_obj(scope, owners_arr, i)
            && adopted_sync_one_owner(scope, global, state, pack, owner).is_err()
        {
            has_doc_owner = true;
        }
    }
    if has_doc_owner || prev_had_host || new_has_host || disabled {
        adopted_sync_global(scope, global, state, pack);
    }
}

webidl_cb!(pub(crate) fn cb_adopted_resync(scope, global, args) -> Option<()> {
    let state = read_slot_obj(scope, global, args.data().int32_value(scope).unwrap_or(-1))?;
    let pack = priv_get_arr(scope, state, PRIV_ADOPTED_PACK);
    let next_gen = fast_i32(scope, state, b"resyncGen").unwrap_or(0).wrapping_add(1);
    set_prop_i32(scope, state, "resyncGen", next_gen);
    if args.length() >= 1 {
        if let Some(sh) = as_obj(args.get(0)) {
            adopted_resync_single_sheet(scope, global, state, sh);
            return None;
        }
    } else {
        let next_epoch = fast_i32(scope, state, b"cacheEpoch").unwrap_or(0).wrapping_add(1);
        set_prop_i32(scope, state, "cacheEpoch", next_epoch);
    }
    if pack_set(scope, state, pack, PACK_OWNERS).is_some_and(|s| s.size() > 0) {
        adopted_sync(scope, global, state, pack);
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
        let (mv, nv) = (v8_str(scope, msg), v8_str(scope, name));
        if let Some(err) = de_ctor.new_instance(scope, &[mv.into(), nv.into()]) {
            scope.throw_exception(err.into());
            return;
        }
    }
    throw_dom_exception(scope, msg, name);
}

fn same_doc_family<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    a: Local<'s, v8::Value>,
    b: Local<'s, v8::Value>,
) -> bool {
    let r1 = as_obj(a)
        .and_then(|o| get_prop(scope, o, "_templateParentDoc"))
        .filter(|x| x.is_object() && !x.is_null())
        .unwrap_or(a);
    let r2 = as_obj(b)
        .and_then(|o| get_prop(scope, o, "_templateParentDoc"))
        .filter(|x| x.is_object() && !x.is_null())
        .unwrap_or(b);
    r1.strict_equals(r2)
}

fn resolve_owner_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'s, v8::Object>,
    host_opt: Option<Local<'_, v8::Object>>,
) -> Option<Local<'s, v8::Value>> {
    // fast-path: non-proxy shadow root / document skips ownerDocument; proxies fall through below.
    if let Some((_, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(owner) {
        if (brand & crate::dom_wrapper::DOM_BRAND_DOCUMENT) != 0 {
            return Some(owner.into());
        }
        if (brand & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) != 0
            && !crate::dom_wrapper::has_child_iframes(scope)
            && crate::webidl::core::v8_util::owner_doc_get(scope, owner.into()).is_none()
            && host_opt.is_some_and(|h| {
                crate::webidl::core::v8_util::owner_doc_get(scope, h.into()).is_none()
                    && fast_nid_u32(scope, h).is_some_and(|hnid| {
                        crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
                            let id = diting_dom::NodeId::new(hnid);
                            d.0.is_connected(id)
                                || d.0.with_node(id, |n| n.parent.is_none()).unwrap_or(false)
                        })
                        .unwrap_or(false)
                    })
            })
            && let Some(md) = crate::webidl::dom::dom_wrap_sel::cached_main_document(scope, global)
        {
            return Some(md);
        }
    } else if fast_i32(scope, owner, b"nodeType") == Some(9) {
        return Some(owner.into());
    }
    fast_prop(scope, owner, b"ownerDocument").filter(|v| v.is_object() && !v.is_null())
}

fn validate_adopted_sheet_with_ctx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    css_ctor: Option<Local<'s, v8::Object>>,
    owner: Local<'s, v8::Object>,
    owner_doc: Option<Local<'s, v8::Value>>,
    item: Local<'s, v8::Value>,
) -> bool {
    if !css_ctor
        .and_then(|c| item.instance_of(scope, c))
        .unwrap_or(false)
    {
        let cname = prop_obj(scope, owner, "constructor")
            .and_then(|c| get_prop(scope, c, "name"))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "undefined".to_string());
        let msg = format!(
            "Failed to set the 'adoptedStyleSheets' property on '{cname}': Failed to convert value to 'CSSStyleSheet'."
        );
        throw_type_error(scope, &msg);
        return false;
    }
    let Some(sh_obj) = as_obj(item) else {
        return false;
    };
    if !fast_bool(scope, sh_obj, b"_constructed") {
        throw_dom_in_owner_realm(
            scope,
            owner,
            "Failed to set the 'adoptedStyleSheets' property: Can't adopt non-constructed stylesheets.",
            "NotAllowedError",
        );
        return false;
    }
    if let (Some(od), Some(cd)) = (
        owner_doc,
        fast_prop(scope, sh_obj, b"_ctorDoc").filter(|v| v.is_object() && !v.is_null()),
    ) && !od.strict_equals(cd)
        && !same_doc_family(scope, od, cd)
    {
        throw_dom_in_owner_realm(
            scope,
            owner,
            "Failed to set the 'adoptedStyleSheets' property: Sharing constructed stylesheets in multiple documents is not allowed.",
            "NotAllowedError",
        );
        return false;
    }
    true
}

fn def_hidden_prop(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
    name: &[u8],
    val: Local<'_, v8::Value>,
) {
    let k = istr(scope, name);
    let _ = owner.define_own_property(scope, k.into(), val, v8::PropertyAttribute::DONT_ENUM);
}

fn write_backing_arr_safe(
    scope: &mut v8::PinScope<'_, '_>,
    backing: Local<'_, v8::Array>,
    items: &[Local<'_, v8::Value>],
) {
    for (i, &item) in items.iter().enumerate() {
        arr_set_data(scope, backing, i as u32, item);
    }
    let lk = istr(scope, b"length");
    let _ = backing.set(
        scope,
        lk.into(),
        v8::Integer::new_from_unsigned(scope, items.len() as u32).into(),
    );
}

pub(crate) fn get_or_create_adopted_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    owner: Local<'s, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(p) = get_prop(scope, owner, "_adoptedProxy").filter(|v| v.is_object()) {
        return p;
    }
    let _ = crate::dom_wrapper::with_fast_realm(scope, |st| st.has_adopted_sheets.set(true));
    let backing = fast_prop(scope, owner, b"_adoptedStyleSheets")
        .and_then(as_arr)
        .unwrap_or_else(|| {
            let a = v8::Array::new(scope, 0);
            def_hidden_prop(scope, owner, b"_adoptedStyleSheets", a.into());
            a
        });
    let Some(state) = priv_get_obj(scope, global, b"diting#g:adoptedState") else {
        return backing.into();
    };
    let handler = v8::Object::new(scope);
    for (trap_name, tag) in [("set", 0i32), ("deleteProperty", 1), ("defineProperty", 2)] {
        let ctx = v8::Array::new_with_elements(
            scope,
            &[
                state.into(),
                owner.into(),
                backing.into(),
                v8::Integer::new(scope, tag).into(),
            ],
        );
        let f = mk_fn(scope, cb_adopted_proxy_trap, trap_name, 3, ctx.into());
        set_prop(scope, handler, trap_name, f.into());
    }
    if let Some(proxy) =
        crate::webidl::core::dispatch::new_platform_proxy(scope, backing.into(), handler)
    {
        def_hidden_prop(scope, owner, b"_adoptedProxy", proxy.into());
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
    let (pack, items, host_opt) = (
        priv_get_arr(scope, state, PRIV_ADOPTED_PACK),
        adopted_owner_sheets(scope, owner),
        adopted_is_shadow(scope, owner),
    );
    if let Some(owners) = pack_set(scope, state, pack, PACK_OWNERS) {
        let _ = if !items.is_empty() {
            owners.add(scope, owner.into()).map(|_| true)
        } else {
            owners.delete(scope, owner.into())
        };
    }
    adopted_update_sheet_owners(scope, state, pack, owner, prev_items, &items);
    if let Some(host) = host_opt {
        let _ = adopted_sync_owner_shadow(scope, global, state, pack, host, &items);
    } else if let Some(rnid) = adopted_iframe_root_nid(scope, owner) {
        adopted_sync_owner_iframe(scope, state, pack, rnid, &items);
        return;
    }
    adopted_sync_global(scope, global, state, pack);
}

fn reflect_forward(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    method: &str,
    args: &[Local<'_, v8::Value>],
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    if let Some(refl) = prop_obj(scope, global, "Reflect")
        && let Some(r) = call_method(scope, refl, method, args)
    {
        rv.set(r);
        return;
    }
    rv.set_bool(false);
}

fn proxy_write_idx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    state: Local<'s, v8::Object>,
    owner: Local<'s, v8::Object>,
    backing: Local<'s, v8::Array>,
    idx: u32,
    val: Local<'s, v8::Value>,
) -> bool {
    let css_ctor = fast_prop(scope, global, b"CSSStyleSheet").and_then(as_obj);
    let host_opt = adopted_is_shadow(scope, owner);
    let owner_doc = resolve_owner_doc(scope, global, owner, host_opt);
    if !validate_adopted_sheet_with_ctx(scope, css_ctor, owner, owner_doc, val) {
        return false;
    }
    let prev_items = adopted_owner_sheets(scope, owner);
    arr_set_data(scope, backing, idx, val);
    adopted_resync_proxy_owner(scope, global, state, owner, &prev_items);
    true
}

webidl_cb!(pub(crate) fn cb_adopted_proxy_trap(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let (state, owner, backing) = (idx_obj(scope, ctx, 0)?, idx_obj(scope, ctx, 1)?, idx_arr(scope, ctx, 2)?);
    let tag = idx_i32(scope, ctx, 3).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let prop = args.get(1);
    let prop_s = if prop.is_symbol() { String::new() } else { prop.to_string(scope).map(|s| s.to_rust_string_lossy(scope)).unwrap_or_default() };
    let idx_opt = parse_array_index(&prop_s);
    match tag {
        0 => {
            let val = args.get(2);
            if prop_s == "length" {
                let Some(new_len) = val.uint32_value(scope) else { throw_type_error(scope, "Invalid ObservableArray length."); return None };
                if new_len > backing.length() { throw_type_error(scope, "Cannot increase length of ObservableArray."); return None }
                let prev = adopted_owner_sheets(scope, owner);
                let lk = istr(scope, b"length");
                let _ = backing.set(scope, lk.into(), v8::Integer::new_from_unsigned(scope, new_len).into());
                adopted_resync_proxy_owner(scope, global, state, owner, &prev);
                rv.set_bool(true);
                return None;
            }
            if let Some(idx) = idx_opt {
                if idx > backing.length() { throw_type_error(scope, "Invalid index for ObservableArray."); return None }
                if proxy_write_idx(scope, global, state, owner, backing, idx, val) { rv.set_bool(true); }
                return None;
            }
            reflect_forward(scope, global, "set", &[backing.into(), prop, val], &mut rv);
        }
        1 => {
            if let Some(idx) = idx_opt {
                let old_len = backing.length();
                if old_len > 0 && idx == old_len - 1 {
                    let prev = adopted_owner_sheets(scope, owner);
                    let _ = backing.delete_index(scope, idx);
                    let lk = istr(scope, b"length");
                    let _ = backing.set(scope, lk.into(), v8::Integer::new_from_unsigned(scope, idx).into());
                    adopted_resync_proxy_owner(scope, global, state, owner, &prev);
                    rv.set_bool(true);
                } else {
                    rv.set_bool(false);
                }
                return None;
            }
            reflect_forward(scope, global, "deleteProperty", &[backing.into(), prop], &mut rv);
        }
        _ => {
            let desc = args.get(2);
            if (prop_s == "length" || idx_opt.is_some()) && let Some(do_obj) = as_obj(desc) {
                let (gk, sk) = (istr(scope, b"get"), istr(scope, b"set"));
                if do_obj.has(scope, gk.into()).unwrap_or(false) || do_obj.has(scope, sk.into()).unwrap_or(false) {
                    throw_type_error(scope, "ObservableArray index cannot be an accessor.");
                    return None;
                }
                if let Some(idx) = idx_opt {
                    if idx > backing.length() { rv.set_bool(false); return None }
                    let val = fast_prop(scope, do_obj, b"value").unwrap_or_else(|| v8::undefined(scope).into());
                    if proxy_write_idx(scope, global, state, owner, backing, idx, val) { rv.set_bool(true); }
                    return None;
                }
            }
            reflect_forward(scope, global, "defineProperty", &[backing.into(), prop, desc], &mut rv);
        }
    }
});

fn collect_sheets_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    pack: Option<Local<'_, v8::Array>>,
    sheets_arg: Local<'s, v8::Value>,
) -> Option<Vec<Local<'s, v8::Value>>> {
    if sheets_arg.is_null_or_undefined() {
        return Some(Vec::new());
    }
    if sheets_arg.is_array()
        && !sheets_arg.is_proxy()
        && let Ok(arr) = Local::<v8::Array>::try_from(sheets_arg)
    {
        let iter_sym = v8::Symbol::get_iterator(scope);
        let fast_ok = pack
            .and_then(|p| p.get_index(scope, PACK_ORIG_ARR_ITER))
            .filter(|v| v.is_function())
            .is_some_and(|orig| {
                arr.get(scope, iter_sym.into())
                    .is_some_and(|c| c.strict_equals(orig))
            });
        if fast_ok {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            return Some(
                (0..arr.length())
                    .map(|i| arr.get_index(scope, i).unwrap_or(undef))
                    .collect(),
            );
        }
    }
    collect_iterable(scope, sheets_arg)
}

pub(crate) fn set_adopted_stylesheets_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    owner: Local<'s, v8::Object>,
    sheets_arg: Local<'s, v8::Value>,
    need_return_proxy: bool,
) -> Option<Local<'s, v8::Value>> {
    let state = priv_get_obj(scope, global, b"diting#g:adoptedState")?;
    set_adopted_stylesheets_with_state(scope, global, state, owner, sheets_arg, need_return_proxy)
}

fn set_adopted_stylesheets_with_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    state: Local<'s, v8::Object>,
    owner: Local<'s, v8::Object>,
    sheets_arg: Local<'s, v8::Value>,
    need_return_proxy: bool,
) -> Option<Local<'s, v8::Value>> {
    let pack = priv_get_arr(scope, state, PRIV_ADOPTED_PACK);
    let items = collect_sheets_fast(scope, pack, sheets_arg)?;
    let host_opt = adopted_is_shadow(scope, owner);
    if !items.is_empty() {
        let css_ctor = fast_prop(scope, global, b"CSSStyleSheet").and_then(as_obj);
        let owner_doc = resolve_owner_doc(scope, global, owner, host_opt);
        for item in &items {
            if !validate_adopted_sheet_with_ctx(scope, css_ctor, owner, owner_doc, *item) {
                return None;
            }
        }
    }

    let _ = crate::dom_wrapper::with_fast_realm(scope, |st| st.has_adopted_sheets.set(true));
    let (prev_items, is_prefix) =
        if let Some(backing) = fast_prop(scope, owner, b"_adoptedStyleSheets").and_then(as_arr) {
            let prev = arr_to_vec(scope, backing);
            let pref = prev.len() <= items.len()
                && prev
                    .iter()
                    .zip(items.iter())
                    .all(|(a, b)| a.strict_equals(*b));
            write_backing_arr_safe(scope, backing, &items);
            (prev, pref)
        } else {
            let backing = v8::Array::new_with_elements(scope, &items);
            def_hidden_prop(scope, owner, b"_adoptedStyleSheets", backing.into());
            (Vec::new(), true)
        };
    let prev_len = prev_items.len();
    let list_opt = need_return_proxy.then(|| get_or_create_adopted_proxy(scope, global, owner));

    if let Some(owners) = pack_set(scope, state, pack, PACK_OWNERS) {
        let _ = if !items.is_empty() {
            owners.add(scope, owner.into()).map(|_| true)
        } else {
            owners.delete(scope, owner.into())
        };
    }
    adopted_update_sheet_owners(scope, state, pack, owner, &prev_items, &items);

    if let Some(host) = host_opt {
        let (analyzed, merged) =
            adopted_sync_owner_shadow(scope, global, state, pack, host, &items);
        let active_set = pack_set(scope, state, pack, PACK_ACTIVE_SHADOW);
        if is_prefix && !items.is_empty() {
            if let (Some(active_set), Some(emitted_tokens)) = (
                active_set,
                pack_set(scope, state, pack, PACK_EMITTED_HOST_TOKENS),
            ) {
                let prev_has_host = analyzed[..prev_len]
                    .iter()
                    .flatten()
                    .any(|(_, i)| !i.token.is_empty());
                let (mut can_fast, mut new_lines, mut new_toks, mut seen_toks) =
                    (true, Vec::new(), Vec::new(), HashSet::new());
                for (_, info) in analyzed[prev_len..]
                    .iter()
                    .flatten()
                    .filter(|(_, i)| !i.shadow_host_lines.is_empty())
                {
                    let tok_v: Local<v8::Value> = istr(scope, info.token.as_bytes()).into();
                    if emitted_tokens.has(scope, tok_v).unwrap_or(false)
                        || !seen_toks.insert(info.token.as_str())
                    {
                        if prev_has_host {
                            can_fast = false;
                            break;
                        }
                    } else {
                        new_toks.push(tok_v);
                        new_lines.extend(info.shadow_host_lines.iter().map(String::as_str));
                    }
                }
                if can_fast {
                    for (item, slot) in items[prev_len..].iter().zip(&analyzed[prev_len..]) {
                        if slot.is_some() {
                            let _ = active_set.add(scope, *item);
                        }
                    }
                    if !new_lines.is_empty() {
                        for tok_v in new_toks {
                            let _ = emitted_tokens.add(scope, tok_v);
                        }
                        let mut next_text = prop_str(scope, state, "lastText").unwrap_or_default();
                        next_text.push_str(&dedup_rev_join(new_lines.iter().rev().copied()));
                        set_prop_str(scope, state, "lastText", &next_text);
                        crate::document::ext_sheet_put(scope, "\0adopted", &next_text);
                    }
                    return list_opt;
                }
            }
        } else {
            let (epoch, host_seq) = epoch_seq(scope, state);
            let touches_host = merged.has_any_host_rules
                || prev_items.iter().any(|item| {
                    as_obj(*item).is_some_and(|sh| {
                        !adopted_analyze_sheet(scope, state, pack, sh, epoch, host_seq)
                            .1
                            .token
                            .is_empty()
                    })
                });
            if !touches_host {
                if let Some(active_set) = active_set {
                    for (item, slot) in items.iter().zip(&analyzed) {
                        if slot.is_some() {
                            let _ = active_set.add(scope, *item);
                        }
                    }
                }
                return list_opt;
            }
        }
        adopted_sync_global(scope, global, state, pack);
        return list_opt;
    }

    if let Some(rnid) = adopted_iframe_root_nid(scope, owner) {
        adopted_sync_owner_iframe(scope, state, pack, rnid, &items);
        return list_opt;
    }

    if is_prefix
        && !items.is_empty()
        && prev_len == 0
        && let Some(active_set) = pack_set(scope, state, pack, PACK_ACTIVE_DOC)
        && items.iter().all(|item| {
            as_obj(*item).is_none_or(|sh| {
                fast_bool(scope, sh, b"disabled")
                    || active_set.has(scope, sh.into()).unwrap_or(false)
            })
        })
    {
        return list_opt;
    }
    adopted_sync_global(scope, global, state, pack);
    list_opt
}

webidl_cb!(pub(crate) fn cb_adopted_set(scope, global, args, mut rv) {
    let Some(state) = read_slot_obj(scope, global, args.data().int32_value(scope).unwrap_or(-1)) else { return };
    let Some(owner) = as_obj(args.get(0)) else { return };
    if let Some(list) = set_adopted_stylesheets_with_state(scope, global, state, owner, args.get(1), true) {
        rv.set(list);
    }
});

webidl_cb!(pub(crate) fn cb_adopted_wrap_method(scope, global, args, mut rv) -> Option<()> {
    let entry = read_slot_obj(scope, global, args.data().int32_value(scope).unwrap_or(-1))?;
    let op = prop_i32(scope, entry, "op").unwrap_or(-1);
    if !super::css_rules_sheet::check_css_sheet_arity(scope, &mut rv, args.length(), op) {
        return None;
    }
    let (orig, state, this) = (prop_fn(scope, entry, "orig")?, prop_obj(scope, entry, "state")?, args.this());
    let gen_before = prop_i32(scope, state, "resyncGen").unwrap_or(0);
    let res = crate::webidl::finalize::finalize_ladders::call_forwarded(scope, orig, this.into(), &args)?;
    if prop_i32(scope, state, "resyncGen").unwrap_or(0) == gen_before {
        adopted_resync_single_sheet(scope, global, state, this);
    }
    rv.set(res);
});

webidl_cb!(
    /// `ShadowRoot.prototype.styleSheets` (excludes `adoptedStyleSheets`).
    pub(crate) fn cb_shadow_stylesheets_get(scope, global, args, mut rv) {
        let sheets = v8::Array::new(scope, 0);
        let mut idx = 0u32;
        let qsel = v8_str(scope, "style, link");
        if let Some(list) = call_method(scope, args.this(), "querySelectorAll", &[qsel.into()]).and_then(as_obj) {
            for i in 0..prop_u32(scope, list, "length").unwrap_or(0) {
                if let Some(el) = list.get_index(scope, i)
                    && let Some(sh) = call_global(scope, global, "_elementSheet", &[el]).filter(|v| v.is_object() && !v.is_null())
                {
                    let _ = sheets.set_index(scope, idx, sh);
                    idx += 1;
                }
            }
        }
        rv.set(call_global(scope, global, "_sheetList", &[sheets.into()]).unwrap_or_else(|| sheets.into()));
    }
);

pub fn install_adopted_sheets(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let state = v8::Object::new(scope);
    let (zero, empty): (Local<v8::Value>, Local<v8::Value>) =
        (v8::Integer::new(scope, 0).into(), v8_str(scope, "").into());
    let orig_arr_iter = fast_prop(scope, global, b"Array")
        .and_then(as_obj)
        .and_then(|c| fast_prop(scope, c, b"prototype"))
        .and_then(as_obj)
        .and_then(|ap| {
            let sym = v8::Symbol::get_iterator(scope);
            ap.get(scope, sym.into())
        })
        .unwrap_or_else(|| v8::undefined(scope).into());
    let pack_vals: [Local<v8::Value>; 8] = [
        v8::Set::new(scope).into(),
        v8::Map::new(scope).into(),
        v8::Map::new(scope).into(),
        v8::Set::new(scope).into(),
        v8::Set::new(scope).into(),
        v8::Set::new(scope).into(),
        v8::Map::new(scope).into(),
        orig_arr_iter,
    ];
    for (k, v) in [
        PACK_OWNERS.1,
        PACK_SHEET_OWNERS.1,
        PACK_HOST_TOKENS.1,
        PACK_ACTIVE_DOC.1,
        PACK_ACTIVE_SHADOW.1,
        PACK_EMITTED_HOST_TOKENS.1,
        PACK_LAST_SHADOW_BY_HOST.1,
    ]
    .iter()
    .zip(&pack_vals[..7])
    {
        set_prop(scope, state, k, *v);
    }
    for (k, v) in [
        ("resyncGen", zero),
        ("cacheEpoch", zero),
        ("hostSeq", zero),
        ("lastText", empty),
    ] {
        set_prop(scope, state, k, v);
    }
    let pack = v8::Array::new_with_elements(scope, &pack_vals);
    priv_set(scope, state, PRIV_ADOPTED_PACK, pack.into());

    let state_slot = alloc_patch_slot(scope, global, state.into());
    let state_v: Local<v8::Value> = v8::Integer::new(scope, state_slot).into();
    let f_resync = mk_fn(scope, cb_adopted_resync, "__adoptedResync", 0, state_v);
    let f_set = mk_fn(scope, cb_adopted_set, "__adoptedSet", 2, state_v);
    set_prop(scope, global, "__adoptedResync", f_resync.into());
    set_prop(scope, global, "__adoptedSet", f_set.into());
    priv_set(scope, global, b"diting#g:adoptedState", state.into());

    if let Some(cs_proto) = fast_prop(scope, global, b"CSSStyleSheet")
        .and_then(as_obj)
        .and_then(|c| fast_prop(scope, c, b"prototype"))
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
            let ev_slot = alloc_patch_slot(scope, global, entry.into());
            let wrapped = mk_fn(
                scope,
                cb_adopted_wrap_method,
                name,
                0,
                v8::Integer::new(scope, ev_slot).into(),
            );
            let k = v8_str(scope, name);
            let mut d = v8::PropertyDescriptor::new_from_value_writable(wrapped.into(), true);
            d.set_configurable(true);
            let _ = cs_proto.define_property(scope, k.into(), &d);
            let _ = call_global(scope, global, "_markNative", &[wrapped.into()]);
        }
    }
    if let Some(sr_proto) = fast_prop(scope, global, b"ShadowRoot")
        .and_then(as_obj)
        .and_then(|c| fast_prop(scope, c, b"prototype"))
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
    let attr = |scope: &mut v8::PinScope<'_, '_>, name: &[u8]| {
        let k = istr(scope, name);
        call_method(scope, el, "getAttribute", &[k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
    };
    const NON_TEXT: &[&str] = &[
        "button", "submit", "reset", "image", "checkbox", "radio", "range", "color", "file",
        "hidden",
    ];
    if tag == "input" {
        return !NON_TEXT.contains(&attr(scope, b"type").as_deref().unwrap_or("text"));
    }
    attr(scope, b"contenteditable")
        .is_some_and(|v| matches!(v.trim(), "" | "true" | "plaintext-only"))
}

webidl_cb!(pub(crate) fn cb_elem_focus_hook(scope, global, args) -> Option<()> {
    let orig = read_patch_slot(scope, global, args.data().int32_value(scope).unwrap_or(-1)).and_then(as_fn)?;
    let _ = crate::webidl::finalize::finalize_ladders::call_forwarded(scope, orig, args.this().into(), &args);
});

webidl_cb!(pub(crate) fn cb_elem_blur_hook(scope, global, args) -> Option<()> {
    let this = args.this();
    let orig = read_patch_slot(scope, global, args.data().int32_value(scope).unwrap_or(-1)).and_then(as_fn)?;
    orig.call(scope, this.into(), &[])?;
    let still_active = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "activeElement"))
        .is_some_and(|ae| ae.strict_equals(this.into()));
    if !still_active {
        crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| d.set_focus_visible(-1, false, false, -1));
    }
});
