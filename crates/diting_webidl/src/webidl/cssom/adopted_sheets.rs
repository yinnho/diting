//! Constructable `adoptedStyleSheets` (`Document` & `ShadowRoot`).
//!
//! Backed by pure-Rust [`crate::dom_core::ConstructedSheetStore`] on `DomCore`
//! and node-owned sheet-ID bindings on `DomTree` (`shadow_adopted_sheets` /
//! `doc_adopted_sheets`):
//! - 100 `ShadowRoot`s sharing 1 constructed `CSSStyleSheet` store ONE
//!   `Arc<str>` in `ConstructedSheetStore` and a 4-byte `u32` ID per `ShadowRoot`.
//! - Zero `\0adopted_shadow:*` writes to `ext_sheets`, zero synthetic
//!   `data-diting-css-host` DOM attributes, zero `:host` leakage into main-doc
//!   `\0adopted`, zero strong V8 references to `ShadowRoot` wrappers, and
//!   strictly scoped invalidation (iframe shadow roots never wipe main-doc
//!   `layout_cache` / `iframe_vp_cache`).

#[path = "adopted_sheets_raw.rs"]
mod raw_cache;

use std::sync::Arc;
use v8::{self, Local};

use diting_dom::NodeId;
use raw_cache::{PRIV_RAW_REPLACE_CSS, try_extract_raw_css};

use super::css_rules_parse::parse_array_index;
use super::cssom_sheets::read_slot_obj;
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, as_set, idx_arr, idx_i32, idx_obj, istr, priv_delete, priv_get, priv_get_arr,
    priv_get_obj, priv_set, prop_fn, prop_i32, prop_obj, prop_set, prop_str, set_prop_i32,
    set_prop_str, webidl_cb,
};
use crate::webidl::dom::dom_wrap_sel::{def_acc_data, mk_fn};
use crate::webidl::fetch::blob_form::{
    call_global, call_method, collect_iterable, get_prop, set_prop, v8_str,
};
use crate::webidl::window::tail_dom_canvas::alloc_patch_slot;

pub(crate) use crate::webidl::dom::custom_elements::{
    cb_elem_blur_hook, cb_elem_focus_hook, cb_shadow_stylesheets_get, is_text_entry_element,
};

const PRIV_VALIDATED_CTOR_DOC: &[u8] = b"diting:adopted_ctor_doc";
const PRIV_SHEET_ID: &[u8] = b"diting:adopted_sheet_id";
const PRIV_ADOPTED_PACK: &[u8] = b"diting#adoptedPack";
const PRIV_ADOPTED_BACKING: &[u8] = b"diting#adoptedBacking";
const PRIV_ADOPTED_PROXY: &[u8] = b"diting#adoptedProxy";
const PRIV_ADOPTED_HANDLER: &[u8] = b"diting#adoptedHandler";
const PRIV_BACKING_OWNER: &[u8] = b"diting#adoptedOwner";
const PACK_OWNERS: (u32, &str) = (0, "owners");
const PACK_ORIG_ARR_ITER: u32 = 7;

#[derive(Clone, Copy)]
enum AdoptedOwner {
    NativeShadow { sr_id: NodeId, host_id: NodeId },
    FallbackShadow,
    IframeDoc { root_nid: NodeId },
    MainDoc,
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

struct AdoptedCtx<'s> {
    global: Local<'s, v8::Object>,
    state: Local<'s, v8::Object>,
    pack: Option<Local<'s, v8::Array>>,
}

impl<'s> AdoptedCtx<'s> {
    #[inline]
    fn new(
        scope: &mut v8::PinScope<'s, '_>,
        global: Local<'s, v8::Object>,
        state: Local<'s, v8::Object>,
    ) -> Self {
        Self {
            global,
            state,
            pack: priv_get_arr(scope, state, PRIV_ADOPTED_PACK),
        }
    }

    #[inline]
    fn set(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        slot: (u32, &str),
    ) -> Option<Local<'s, v8::Set>> {
        self.pack
            .and_then(|p| p.get_index(scope, slot.0))
            .and_then(as_set)
            .or_else(|| prop_set(scope, self.state, slot.1))
    }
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

#[inline]
fn get_sheet_id(scope: &mut v8::PinScope<'_, '_>, sheet: Local<'_, v8::Object>) -> Option<u32> {
    priv_get(scope, sheet, PRIV_SHEET_ID)
        .and_then(|v| v.uint32_value(scope))
        .filter(|&id| id != 0)
}

fn extract_sheet_css(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sheet: Local<'_, v8::Object>,
) -> (Arc<str>, Option<String>) {
    let base_url_opt = fast_bool(scope, sheet, b"_constructed")
        .then(|| prop_str(scope, sheet, "_baseURL").filter(|s| !s.is_empty()))
        .flatten();
    let rules_opt = fast_prop(scope, sheet, b"_rules").and_then(as_arr);
    if let Some(rules) = rules_opt
        && let Some(raw_arc) = try_extract_raw_css(
            scope,
            global,
            sheet,
            rules.length(),
            base_url_opt.as_deref(),
        )
    {
        return (raw_arc, base_url_opt);
    }
    let mut lines = Vec::new();
    if let Some(rules) = rules_opt {
        let len = rules.length().min(65_536);
        lines.reserve(len.min(256) as usize);
        for i in 0..len {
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
            lines.push(t);
        }
    }
    (Arc::from(lines.join("\n")), base_url_opt)
}

/// Ensure `sheet` has a monotonic `u32` ID stored in `PRIV_SHEET_ID` and a live
/// backing record in `DomCore::constructed_sheets`. On repeat adoptions (e.g.,
/// 100 `<todo-item>` hosts sharing one `CSSStyleSheet`), this returns in O(1)
/// with zero JS rule reads and zero allocations.
fn ensure_sheet_registered(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sheet: Local<'_, v8::Object>,
) -> Option<u32> {
    let existing = get_sheet_id(scope, sheet);
    if let Some(id) = existing {
        let present = crate::dom_core::with_dom_core_ref(scope, |c| {
            c.constructed_sheets.borrow().contains(id)
        })
        .unwrap_or(false);
        if present {
            return Some(id);
        }
    }
    let disabled = fast_bool(scope, sheet, b"disabled");
    let (raw_css, base_url) = extract_sheet_css(scope, global, sheet);
    let id = crate::dom_core::with_dom_core_ref(scope, |c| {
        let mut store = c.constructed_sheets.borrow_mut();
        let sid = existing.unwrap_or_else(|| store.alloc_id());
        let _ = store.upsert_arc(sid, raw_css, base_url.as_deref(), disabled);
        sid
    })?;
    if existing != Some(id) {
        let id_v: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, id).into();
        priv_set(scope, sheet, PRIV_SHEET_ID, id_v);
    }
    Some(id)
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

/// Classify `owner` using native packed DOM brand + `DomTree::shadow_host`
/// without reading the JS `_host` own property (Track 22B removes `_host`).
fn classify_adopted_owner(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
) -> AdoptedOwner {
    // fast-path: packed ShadowRoot / Document brand check; proxies fall through below.
    if let Some((nid_i, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(owner) {
        if (brand & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) != 0 {
            if let Ok(sr_raw) = u32::try_from(nid_i) {
                let sr_id = NodeId::new(sr_raw);
                if let Some(host_id) =
                    crate::dom_wrapper::with_fast_dom_tree(scope, |d| d.0.shadow_host(sr_id))
                        .flatten()
                {
                    return AdoptedOwner::NativeShadow { sr_id, host_id };
                }
            }
            return AdoptedOwner::FallbackShadow;
        }
        if (brand & crate::dom_wrapper::DOM_BRAND_DOCUMENT) != 0 {
            if let Some(rnid) = adopted_iframe_root_nid(scope, owner) {
                return AdoptedOwner::IframeDoc {
                    root_nid: NodeId::new(rnid),
                };
            }
            return AdoptedOwner::MainDoc;
        }
    }
    // Slow/proxy fallback (R-FAST-FALLBACK): unwrap proxy or check JS `host` / `_root`.
    if let Some(sr_raw) =
        crate::dom_wrapper::dom_node_nid(scope, owner).and_then(|n| u32::try_from(n).ok())
    {
        let sr_id = NodeId::new(sr_raw);
        if let Some(host_id) =
            crate::dom_wrapper::with_fast_dom_tree(scope, |d| d.0.shadow_host(sr_id)).flatten()
        {
            return AdoptedOwner::NativeShadow { sr_id, host_id };
        }
    }
    if let Some(host) = fast_prop(scope, owner, b"host").and_then(as_obj)
        && fast_i32(scope, host, b"nodeType") == Some(1)
    {
        return AdoptedOwner::FallbackShadow;
    }
    if let Some(rnid) = adopted_iframe_root_nid(scope, owner) {
        return AdoptedOwner::IframeDoc {
            root_nid: NodeId::new(rnid),
        };
    }
    AdoptedOwner::MainDoc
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

#[inline]
pub(crate) fn get_adopted_backing_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    priv_get_arr(scope, owner, PRIV_ADOPTED_BACKING)
        .or_else(|| fast_prop(scope, owner, b"_adoptedStyleSheets").and_then(as_arr))
}

#[inline]
fn set_adopted_backing_arr(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
    owner_kind: AdoptedOwner,
    backing: Local<'_, v8::Array>,
) {
    priv_set(scope, backing.into(), PRIV_BACKING_OWNER, owner.into());
    priv_set(scope, owner, PRIV_ADOPTED_BACKING, backing.into());
    // Keep `_adoptedStyleSheets` hidden property on Documents (read by `anim_transition.rs`);
    // ShadowRoots keep zero own JS properties (avoiding V8 Map transitions & LookupIterator).
    if matches!(
        owner_kind,
        AdoptedOwner::MainDoc | AdoptedOwner::IframeDoc { .. }
    ) {
        def_hidden_prop(scope, owner, b"_adoptedStyleSheets", backing.into());
    }
}

fn adopted_owner_sheets<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Value>> {
    get_adopted_backing_arr(scope, owner)
        .map(|a| arr_to_vec(scope, a))
        .unwrap_or_default()
}

fn collect_sheet_ids(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    items: &[Local<'_, v8::Value>],
) -> Vec<u32> {
    let mut ids = Vec::with_capacity(items.len());
    for &item in items {
        if let Some(sh) = as_obj(item)
            && let Some(id) = ensure_sheet_registered(scope, global, sh)
        {
            ids.push(id);
        }
    }
    ids
}

fn sync_doc_ext_sheet_from_store(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: &AdoptedCtx<'_>,
    doc_root: NodeId,
    is_main_doc: bool,
) {
    let text = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
        let ids = dom.doc_adopted_sheet_ids(doc_root);
        let store = c.constructed_sheets.borrow();
        store.join_active_css(ids.as_slice())
    })
    .unwrap_or_default();
    if is_main_doc {
        if text != prop_str(scope, ctx.state, "lastText").unwrap_or_default() {
            set_prop_str(scope, ctx.state, "lastText", &text);
            crate::document::ext_sheet_put(scope, "\0adopted", &text);
        }
    } else {
        crate::document::ext_sheet_put(
            scope,
            &format!("\0adopted_iframe:{}", doc_root.raw()),
            &text,
        );
    }
}

fn maybe_prune_constructed_store(scope: &v8::PinScope<'_, '_>) {
    let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
        if c.constructed_sheets.borrow().len() > 128 {
            let live = dom.collect_referenced_constructed_sheets();
            c.constructed_sheets
                .borrow_mut()
                .retain_ids(|id| live.contains(&id));
        }
    });
}

fn adopted_apply_owner_sync<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: &AdoptedCtx<'s>,
    owner: Local<'s, v8::Object>,
    owner_kind: AdoptedOwner,
    items: &[Local<'s, v8::Value>],
) {
    match owner_kind {
        AdoptedOwner::NativeShadow { sr_id, .. } => {
            // Hot path: when <= 4 sheets all carry a warm `PRIV_SHEET_ID`,
            // verify presence, bind `shadow_adopted_sheets`, and prune in ONE
            // single `with_fast_dom_core_tree` borrow (zero extra borrows, zero
            // `ext_sheets` copies, zero synthetic attrs, zero V8 retainers).
            if items.len() <= 4 {
                let mut inline_ids = [0u32; 4];
                let mut n = 0usize;
                let mut all_have_id = true;
                for &item in items {
                    if let Some(sh) = as_obj(item) {
                        if let Some(id) = get_sheet_id(scope, sh) {
                            inline_ids[n] = id;
                            n += 1;
                        } else {
                            all_have_id = false;
                            break;
                        }
                    }
                }
                if all_have_id {
                    let applied =
                        crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, h| {
                            let present = {
                                let store = c.constructed_sheets.borrow();
                                inline_ids[..n].iter().all(|&id| store.contains(id))
                            };
                            if !present {
                                return false;
                            }
                            let (changed, connected) =
                                dom.set_shadow_adopted_sheets(sr_id, &inline_ids[..n]);
                            if changed {
                                c.bump_mutation_epoch();
                                h.invalidate_layout(connected);
                            }
                            if c.constructed_sheets.borrow().len() > 128 {
                                let live = dom.collect_referenced_constructed_sheets();
                                c.constructed_sheets
                                    .borrow_mut()
                                    .retain_ids(|id| live.contains(&id));
                            }
                            true
                        });
                    if applied == Some(true) {
                        return;
                    }
                }
                let mut m = 0usize;
                for &item in items {
                    if let Some(sh) = as_obj(item)
                        && let Some(id) = ensure_sheet_registered(scope, ctx.global, sh)
                    {
                        inline_ids[m] = id;
                        m += 1;
                    }
                }
                let _ = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, h| {
                    let (changed, connected) =
                        dom.set_shadow_adopted_sheets(sr_id, &inline_ids[..m]);
                    if changed {
                        c.bump_mutation_epoch();
                        h.invalidate_layout(connected);
                    }
                    if c.constructed_sheets.borrow().len() > 128 {
                        let live = dom.collect_referenced_constructed_sheets();
                        c.constructed_sheets
                            .borrow_mut()
                            .retain_ids(|id| live.contains(&id));
                    }
                });
                return;
            }
            let heap_ids = collect_sheet_ids(scope, ctx.global, items);
            let _ = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, h| {
                let (changed, connected) = dom.set_shadow_adopted_sheets(sr_id, &heap_ids);
                if changed {
                    c.bump_mutation_epoch();
                    h.invalidate_layout(connected);
                }
                if c.constructed_sheets.borrow().len() > 128 {
                    let live = dom.collect_referenced_constructed_sheets();
                    c.constructed_sheets
                        .borrow_mut()
                        .retain_ids(|id| live.contains(&id));
                }
            });
        }
        AdoptedOwner::FallbackShadow => {}
        AdoptedOwner::IframeDoc { root_nid } => {
            if let Some(owners) = ctx.set(scope, PACK_OWNERS) {
                let _ = if !items.is_empty() {
                    owners.add(scope, owner.into()).map(|_| true)
                } else {
                    owners.delete(scope, owner.into())
                };
                if owners.size() == 0 {
                    let _ = crate::dom_wrapper::with_fast_realm(scope, |st| {
                        st.has_adopted_sheets.set(false);
                    });
                }
            }
            let ids = collect_sheet_ids(scope, ctx.global, items);
            let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
                if dom.set_doc_adopted_sheets(root_nid, &ids) {
                    c.bump_mutation_epoch();
                }
            });
            sync_doc_ext_sheet_from_store(scope, ctx, root_nid, false);
            maybe_prune_constructed_store(scope);
        }
        AdoptedOwner::MainDoc => {
            if let Some(owners) = ctx.set(scope, PACK_OWNERS) {
                let _ = if !items.is_empty() {
                    owners.add(scope, owner.into()).map(|_| true)
                } else {
                    owners.delete(scope, owner.into())
                };
                if owners.size() == 0 {
                    let _ = crate::dom_wrapper::with_fast_realm(scope, |st| {
                        st.has_adopted_sheets.set(false);
                    });
                }
            }
            let ids = collect_sheet_ids(scope, ctx.global, items);
            let doc_root_opt = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
                let doc = dom.document();
                if dom.set_doc_adopted_sheets(doc, &ids) {
                    c.bump_mutation_epoch();
                }
                doc
            });
            if let Some(doc_root) = doc_root_opt {
                sync_doc_ext_sheet_from_store(scope, ctx, doc_root, true);
            }
            maybe_prune_constructed_store(scope);
        }
    }
}

fn adopted_resync_single_sheet<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: &AdoptedCtx<'s>,
    sh: Local<'s, v8::Object>,
    clear_raw: bool,
) {
    if clear_raw {
        priv_delete(scope, sh, PRIV_RAW_REPLACE_CSS);
    }
    let Some(sheet_id) = get_sheet_id(scope, sh) else {
        return;
    };
    let disabled = fast_bool(scope, sh, b"disabled");
    let (raw_css, base_url) = extract_sheet_css(scope, ctx.global, sh);
    let updated = crate::dom_core::with_dom_core_ref(scope, |c| {
        let (changed, _) = c.constructed_sheets.borrow_mut().upsert_arc(
            sheet_id,
            raw_css,
            base_url.as_deref(),
            disabled,
        );
        changed
    })
    .unwrap_or(false);
    if !updated {
        return;
    }

    // 1. Mark all adopting ShadowRoots dirty in pure Rust (zero JS retainers).
    let _ = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, h| {
        let (any_main, any_sub) = dom.mark_shadow_adopted_sheet_mutated(sheet_id);
        if any_main {
            c.bump_mutation_epoch();
            h.invalidate_layout(true);
        } else if any_sub {
            c.bump_mutation_epoch();
            h.invalidate_layout(false);
        }
    });

    // 2. Re-sync any adopting Document owners (main doc or iframe doc).
    let doc_updates = crate::dom_core::with_dom_core_and_tree(scope, |_, dom| {
        let main_doc = dom.document();
        let roots = dom.doc_roots_with_adopted_sheet(sheet_id);
        (main_doc, roots)
    });
    if let Some((main_doc, roots)) = doc_updates {
        for doc_root in roots {
            let is_main = doc_root == main_doc;
            if !is_main {
                let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
                    let ids = dom.doc_adopted_sheet_ids(doc_root);
                    let _ = dom.set_doc_adopted_sheets(doc_root, &[]);
                    let _ = dom.set_doc_adopted_sheets(doc_root, ids.as_slice());
                    c.bump_mutation_epoch();
                });
            }
            sync_doc_ext_sheet_from_store(scope, ctx, doc_root, is_main);
        }
    }
}

fn adopted_sync_all_docs<'s>(scope: &mut v8::PinScope<'s, '_>, ctx: &AdoptedCtx<'s>) {
    let Some(owners_set) = ctx.set(scope, PACK_OWNERS) else {
        return;
    };
    let owners_arr = owners_set.as_array(scope);
    let mut has_main_owner = false;
    for oi in 0..owners_arr.length() {
        let Some(owner) = idx_obj(scope, owners_arr, oi) else {
            continue;
        };
        let kind = classify_adopted_owner(scope, owner);
        match kind {
            AdoptedOwner::MainDoc => {
                has_main_owner = true;
                let items = adopted_owner_sheets(scope, owner);
                adopted_apply_owner_sync(scope, ctx, owner, kind, &items);
            }
            AdoptedOwner::IframeDoc { .. } => {
                let items = adopted_owner_sheets(scope, owner);
                adopted_apply_owner_sync(scope, ctx, owner, kind, &items);
            }
            AdoptedOwner::NativeShadow { .. } | AdoptedOwner::FallbackShadow => {}
        }
    }
    if !has_main_owner {
        let main_doc_opt = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
            let doc = dom.document();
            if dom.set_doc_adopted_sheets(doc, &[]) {
                c.bump_mutation_epoch();
            }
            doc
        });
        if let Some(doc_root) = main_doc_opt {
            sync_doc_ext_sheet_from_store(scope, ctx, doc_root, true);
        }
    }
}

webidl_cb!(pub(crate) fn cb_adopted_resync(scope, global, args) -> Option<()> {
    let state = read_slot_obj(scope, global, args.data().int32_value(scope).unwrap_or(-1))?;
    let ctx = AdoptedCtx::new(scope, global, state);
    let next_gen = fast_i32(scope, state, b"resyncGen").unwrap_or(0).wrapping_add(1);
    set_prop_i32(scope, state, "resyncGen", next_gen);
    if args.length() >= 1 {
        if let Some(sh) = as_obj(args.get(0)) {
            adopted_resync_single_sheet(scope, &ctx, sh, true);
            return None;
        }
    } else {
        let next_epoch = fast_i32(scope, state, b"cacheEpoch").unwrap_or(0).wrapping_add(1);
        set_prop_i32(scope, state, "cacheEpoch", next_epoch);
    }
    adopted_sync_all_docs(scope, &ctx);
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
    owner_kind: AdoptedOwner,
) -> Option<Local<'s, v8::Value>> {
    match owner_kind {
        AdoptedOwner::MainDoc | AdoptedOwner::IframeDoc { .. } => return Some(owner.into()),
        AdoptedOwner::NativeShadow { host_id, .. } => {
            if let Some(od) = crate::webidl::core::v8_util::owner_doc_get(scope, owner.into())
                .filter(|v| v.is_object() && !v.is_null())
            {
                return Some(od);
            }
            if !crate::dom_wrapper::has_child_iframes(scope)
                && crate::dom_wrapper::with_fast_dom_tree(scope, |d| d.0.is_connected(host_id))
                    .unwrap_or(false)
                && let Some(md) =
                    crate::webidl::dom::dom_wrap_sel::cached_main_document(scope, global)
            {
                return Some(md);
            }
        }
        AdoptedOwner::FallbackShadow => {}
    }
    fast_prop(scope, owner, b"ownerDocument").filter(|v| v.is_object() && !v.is_null())
}

const MSG_MULTI_DOC: &str = "Failed to set the 'adoptedStyleSheets' property: Sharing constructed stylesheets in multiple documents is not allowed.";

fn check_ctor_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'s, v8::Object>,
    owner_doc: Option<Local<'s, v8::Value>>,
    ctor_doc: Local<'s, v8::Value>,
) -> bool {
    if ctor_doc.is_true()
        || owner_doc
            .is_none_or(|od| od.strict_equals(ctor_doc) || same_doc_family(scope, od, ctor_doc))
    {
        return true;
    }
    throw_dom_in_owner_realm(scope, owner, MSG_MULTI_DOC, "NotAllowedError");
    false
}

fn validate_adopted_sheet_with_ctx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    css_ctor_cache: &mut Option<Option<Local<'s, v8::Object>>>,
    owner: Local<'s, v8::Object>,
    owner_doc: Option<Local<'s, v8::Value>>,
    item: Local<'s, v8::Value>,
) -> bool {
    if let Some(sh_obj) = as_obj(item)
        && let Some(cached_cd) = priv_get(scope, sh_obj, PRIV_VALIDATED_CTOR_DOC)
    {
        return check_ctor_doc(scope, owner, owner_doc, cached_cd);
    }
    let css_ctor = *css_ctor_cache
        .get_or_insert_with(|| fast_prop(scope, global, b"CSSStyleSheet").and_then(as_obj));
    if !css_ctor
        .and_then(|c| item.instance_of(scope, c))
        .unwrap_or(false)
    {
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
    if !fast_bool(scope, sh_obj, b"_constructed") {
        throw_dom_in_owner_realm(
            scope,
            owner,
            "Failed to set the 'adoptedStyleSheets' property: Can't adopt non-constructed stylesheets.",
            "NotAllowedError",
        );
        return false;
    }
    let ctor_doc = fast_prop(scope, sh_obj, b"_ctorDoc").filter(|v| v.is_object() && !v.is_null());
    if let Some(cd) = ctor_doc
        && !check_ctor_doc(scope, owner, owner_doc, cd)
    {
        return false;
    }
    let tag_v: Local<v8::Value> = ctor_doc.unwrap_or_else(|| v8::Boolean::new(scope, true).into());
    priv_set(scope, sh_obj, PRIV_VALIDATED_CTOR_DOC, tag_v);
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

fn get_or_create_shared_adopted_handler<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(h) = priv_get_obj(scope, state, PRIV_ADOPTED_HANDLER) {
        return h;
    }
    let handler = v8::Object::new(scope);
    for (trap_name, tag) in [("set", 0i32), ("deleteProperty", 1), ("defineProperty", 2)] {
        let ctx = v8::Array::new_with_elements(
            scope,
            &[state.into(), v8::Integer::new(scope, tag).into()],
        );
        let f = mk_fn(scope, cb_adopted_proxy_trap, trap_name, 3, ctx.into());
        set_prop(scope, handler, trap_name, f.into());
    }
    priv_set(scope, state, PRIV_ADOPTED_HANDLER, handler.into());
    handler
}

pub(crate) fn get_or_create_adopted_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    owner: Local<'s, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(p) = priv_get(scope, owner, PRIV_ADOPTED_PROXY).filter(|v| v.is_object()) {
        return p;
    }
    let owner_kind = classify_adopted_owner(scope, owner);
    if matches!(
        owner_kind,
        AdoptedOwner::MainDoc | AdoptedOwner::IframeDoc { .. }
    ) {
        let _ = crate::dom_wrapper::with_fast_realm(scope, |st| st.has_adopted_sheets.set(true));
    }
    let backing = get_adopted_backing_arr(scope, owner).unwrap_or_else(|| {
        let a = v8::Array::new(scope, 0);
        set_adopted_backing_arr(scope, owner, owner_kind, a);
        a
    });
    if priv_get(scope, backing.into(), PRIV_BACKING_OWNER).is_none() {
        priv_set(scope, backing.into(), PRIV_BACKING_OWNER, owner.into());
    }
    let Some(state) = priv_get_obj(scope, global, b"diting#g:adoptedState") else {
        return backing.into();
    };
    let handler = get_or_create_shared_adopted_handler(scope, state);
    if let Some(proxy) =
        crate::webidl::core::dispatch::new_platform_proxy(scope, backing.into(), handler)
    {
        priv_set(scope, owner, PRIV_ADOPTED_PROXY, proxy.into());
        proxy.into()
    } else {
        backing.into()
    }
}

fn adopted_resync_proxy_owner_with_kind<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    state: Local<'s, v8::Object>,
    owner: Local<'s, v8::Object>,
    owner_kind: AdoptedOwner,
    backing: Local<'_, v8::Array>,
) {
    let ctx = AdoptedCtx::new(scope, global, state);
    let len = backing.length();
    if len <= 4 {
        let mut items = [v8::undefined(scope).into(); 4];
        let mut n = 0usize;
        for i in 0..len {
            if let Some(sv) = backing.get_index(scope, i) {
                items[n] = sv;
                n += 1;
            }
        }
        adopted_apply_owner_sync(scope, &ctx, owner, owner_kind, &items[..n]);
        return;
    }
    let items = arr_to_vec(scope, backing);
    adopted_apply_owner_sync(scope, &ctx, owner, owner_kind, &items);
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
    let mut css_ctor_cache = None;
    let owner_kind = classify_adopted_owner(scope, owner);
    let owner_doc = resolve_owner_doc(scope, global, owner, owner_kind);
    if !validate_adopted_sheet_with_ctx(scope, global, &mut css_ctor_cache, owner, owner_doc, val) {
        return false;
    }
    arr_set_data(scope, backing, idx, val);
    adopted_resync_proxy_owner_with_kind(scope, global, state, owner, owner_kind, backing);
    true
}

webidl_cb!(pub(crate) fn cb_adopted_proxy_trap(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let state = idx_obj(scope, ctx, 0)?;
    let (owner, backing, tag) = if ctx.length() >= 4 {
        (
            idx_obj(scope, ctx, 1)?,
            idx_arr(scope, ctx, 2)?,
            idx_i32(scope, ctx, 3).unwrap_or(-1),
        )
    } else {
        let backing = as_arr(args.get(0))?;
        let owner = priv_get_obj(scope, backing.into(), PRIV_BACKING_OWNER)?;
        (owner, backing, idx_i32(scope, ctx, 1).unwrap_or(-1))
    };
    let prop = args.get(1);
    let mut prop_buf = [0u8; 32];
    let prop_owned: String;
    let prop_s: &str = if prop.is_symbol() {
        ""
    } else if let Ok(ps) = Local::<v8::String>::try_from(prop) {
        match crate::dom_wrapper::v8_str_ascii_fast(scope, ps, &mut prop_buf) {
            Some(a) => a,
            None => {
                prop_owned = ps.to_rust_string_lossy(scope);
                &prop_owned
            }
        }
    } else {
        prop_owned = prop
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        &prop_owned
    };
    let idx_opt = parse_array_index(prop_s);
    match tag {
        0 => {
            let val = args.get(2);
            if prop_s == "length" {
                let Some(new_len) = val.uint32_value(scope) else {
                    throw_type_error(scope, "Invalid ObservableArray length.");
                    return None;
                };
                let cur_len = backing.length();
                if new_len > cur_len {
                    throw_type_error(scope, "Cannot increase length of ObservableArray.");
                    return None;
                }
                // `Array.prototype.push` always writes `length = newLen` right
                // after setting `backing[oldLen] = item`: skip redundant resync!
                if new_len == cur_len {
                    rv.set_bool(true);
                    return None;
                }
                let lk = istr(scope, b"length");
                let _ = backing.set(
                    scope,
                    lk.into(),
                    v8::Integer::new_from_unsigned(scope, new_len).into(),
                );
                let global = scope.get_current_context().global(scope);
                let owner_kind = classify_adopted_owner(scope, owner);
                adopted_resync_proxy_owner_with_kind(
                    scope, global, state, owner, owner_kind, backing,
                );
                rv.set_bool(true);
                return None;
            }
            if let Some(idx) = idx_opt {
                if idx > backing.length() {
                    throw_type_error(scope, "Invalid index for ObservableArray.");
                    return None;
                }
                let global = scope.get_current_context().global(scope);
                if proxy_write_idx(scope, global, state, owner, backing, idx, val) {
                    rv.set_bool(true);
                }
                return None;
            }
            let global = scope.get_current_context().global(scope);
            reflect_forward(scope, global, "set", &[backing.into(), prop, val], &mut rv);
        }
        1 => {
            if let Some(idx) = idx_opt {
                let old_len = backing.length();
                if old_len > 0 && idx == old_len - 1 {
                    let _ = backing.delete_index(scope, idx);
                    let lk = istr(scope, b"length");
                    let _ = backing.set(
                        scope,
                        lk.into(),
                        v8::Integer::new_from_unsigned(scope, idx).into(),
                    );
                    let global = scope.get_current_context().global(scope);
                    let owner_kind = classify_adopted_owner(scope, owner);
                    adopted_resync_proxy_owner_with_kind(
                        scope, global, state, owner, owner_kind, backing,
                    );
                    rv.set_bool(true);
                } else {
                    rv.set_bool(false);
                }
                return None;
            }
            let global = scope.get_current_context().global(scope);
            reflect_forward(
                scope,
                global,
                "deleteProperty",
                &[backing.into(), prop],
                &mut rv,
            );
        }
        _ => {
            let desc = args.get(2);
            if (prop_s == "length" || idx_opt.is_some()) && let Some(do_obj) = as_obj(desc) {
                let (gk, sk) = (istr(scope, b"get"), istr(scope, b"set"));
                if do_obj.has(scope, gk.into()).unwrap_or(false)
                    || do_obj.has(scope, sk.into()).unwrap_or(false)
                {
                    throw_type_error(scope, "ObservableArray index cannot be an accessor.");
                    return None;
                }
                if let Some(idx) = idx_opt {
                    if idx > backing.length() {
                        rv.set_bool(false);
                        return None;
                    }
                    let val = fast_prop(scope, do_obj, b"value")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let global = scope.get_current_context().global(scope);
                    if proxy_write_idx(scope, global, state, owner, backing, idx, val) {
                        rv.set_bool(true);
                    }
                    return None;
                }
            }
            let global = scope.get_current_context().global(scope);
            reflect_forward(
                scope,
                global,
                "defineProperty",
                &[backing.into(), prop, desc],
                &mut rv,
            );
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
    let ctx = AdoptedCtx::new(scope, global, state);
    let items = collect_sheets_fast(scope, ctx.pack, sheets_arg)?;
    let owner_kind = classify_adopted_owner(scope, owner);
    if !items.is_empty() {
        let mut css_ctor_cache = None;
        let owner_doc = resolve_owner_doc(scope, global, owner, owner_kind);
        for item in &items {
            if !validate_adopted_sheet_with_ctx(
                scope,
                global,
                &mut css_ctor_cache,
                owner,
                owner_doc,
                *item,
            ) {
                return None;
            }
        }
    }
    if matches!(
        owner_kind,
        AdoptedOwner::MainDoc | AdoptedOwner::IframeDoc { .. }
    ) {
        let _ = crate::dom_wrapper::with_fast_realm(scope, |st| st.has_adopted_sheets.set(true));
    }
    if let Some(backing) = get_adopted_backing_arr(scope, owner) {
        write_backing_arr_safe(scope, backing, &items);
    } else {
        let backing = v8::Array::new_with_elements(scope, &items);
        set_adopted_backing_arr(scope, owner, owner_kind, backing);
    }
    let list_opt = need_return_proxy.then(|| get_or_create_adopted_proxy(scope, global, owner));
    adopted_apply_owner_sync(scope, &ctx, owner, owner_kind, &items);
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
    let raw_replace = (op == 3 && args.length() >= 1)
        .then(|| args.get(0))
        .filter(|v| v.is_string());
    if op == 3 {
        if let Some(rv_css) = raw_replace {
            priv_set(scope, this, PRIV_RAW_REPLACE_CSS, rv_css);
        } else {
            priv_delete(scope, this, PRIV_RAW_REPLACE_CSS);
        }
    } else if op != 2 {
        priv_delete(scope, this, PRIV_RAW_REPLACE_CSS);
    }
    if prop_i32(scope, state, "resyncGen").unwrap_or(0) == gen_before {
        let ctx = AdoptedCtx::new(scope, global, state);
        adopted_resync_single_sheet(scope, &ctx, this, raw_replace.is_none());
    }
    rv.set(res);
});

fn proto_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctor: &[u8],
) -> Option<Local<'s, v8::Object>> {
    fast_prop(scope, global, ctor)
        .and_then(as_obj)
        .and_then(|c| fast_prop(scope, c, b"prototype"))
        .and_then(as_obj)
}

pub fn install_adopted_sheets(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let state = v8::Object::new(scope);
    let (zero, empty): (Local<v8::Value>, Local<v8::Value>) =
        (v8::Integer::new(scope, 0).into(), v8_str(scope, "").into());
    let orig_arr_iter = proto_of(scope, global, b"Array")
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
    let pack_keys = [
        PACK_OWNERS.1,
        "sheetOwners",
        "hostGroupTokens",
        "activeDocSheets",
        "activeShadowSheets",
        "emittedHostTokens",
        "lastShadowByHost",
    ];
    for (&k, &v) in pack_keys.iter().zip(&pack_vals[..7]) {
        set_prop(scope, state, k, v);
    }
    for (k, v) in [
        ("resyncGen", zero),
        ("cacheEpoch", zero),
        ("hostSeq", zero),
        ("lastText", empty),
    ] {
        set_prop(scope, state, k, v);
    }
    priv_set(
        scope,
        state,
        PRIV_ADOPTED_PACK,
        v8::Array::new_with_elements(scope, &pack_vals).into(),
    );

    let state_slot = alloc_patch_slot(scope, global, state.into());
    let state_v: Local<v8::Value> = v8::Integer::new(scope, state_slot).into();
    let f_resync = mk_fn(scope, cb_adopted_resync, "__adoptedResync", 0, state_v);
    let f_set = mk_fn(scope, cb_adopted_set, "__adoptedSet", 2, state_v);
    set_prop(scope, global, "__adoptedResync", f_resync.into());
    set_prop(scope, global, "__adoptedSet", f_set.into());
    priv_set(scope, global, b"diting#g:adoptedState", state.into());

    if let Some(cs_proto) = proto_of(scope, global, b"CSSStyleSheet") {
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
            let mut d = v8::PropertyDescriptor::new_from_value_writable(wrapped.into(), true);
            d.set_configurable(true);
            let k = v8_str(scope, name);
            let _ = cs_proto.define_property(scope, k.into(), &d);
            let _ = call_global(scope, global, "_markNative", &[wrapped.into()]);
        }
    }
    if let Some(sr_proto) = proto_of(scope, global, b"ShadowRoot") {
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
