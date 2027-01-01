//! Split from `collections_api.rs`: `HTMLOptionsCollection` / `RadioNodeList` /
//! `HTMLFormControlsCollection` callbacks plus tamper-proof static `NodeList`
//! factory and prototype accessors (`length`, `item`).

use super::collections_api::{PRIV_COLL_RADIOS, lookup_controls, slot_arr, store_slot};
use crate::webidl::core::convert::{dom_string, illegal_invocation, unsigned_long};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{as_arr, as_obj, idx_obj, istr, priv_get, priv_set, webidl_cb};
use crate::webidl::core::value_families::{
    call_method, define_method_on, push_hide_list, require_args,
};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{define_accessor, make_native_fn};
use v8::{Local, Name, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_static_nl_make, cb_static_nl_len, cb_static_nl_item,
);

#[inline]
fn static_nl_len_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting#static-nl-len")
}

#[inline]
fn static_nl_items_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting#static-nl-items")
}

#[inline]
fn format_u32_stack(mut n: u32, buf: &mut [u8; 16]) -> &[u8] {
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    &buf[pos..]
}

// ---------------------------------------------------------------------------
// Tamper-proof static NodeList factory & NodeList.prototype.{length, item}
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_static_nl_make(scope, global, args, mut rv) -> Option<()> {
    let nl = super::dom_shims_events::alloc_nodelist_obj(scope, global)?;

    let mut len = 0u32;
    let els_opt = as_obj(args.get(0));
    if let Some(els) = els_opt {
        let lk = istr(scope, b"length");
        len = els
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(1_000_000);
    }
    let items_copy = v8::Array::new(scope, len.min(i32::MAX as u32) as i32);
    if let Some(els) = els_opt {
        let mut idx_buf = [0u8; 16];
        for i in 0..len {
            if scope.is_execution_terminating() {
                break;
            }
            if let Some(v) = els.get_index(scope, i) {
                items_copy.set_index(scope, i, v);
                let idx_bytes = format_u32_stack(i, &mut idx_buf);
                if let Some(ik) =
                    v8::String::new_from_one_byte(scope, idx_bytes, v8::NewStringType::Normal)
                {
                    let _ = nl.define_own_property(scope, ik.into(), v, PropertyAttribute::READ_ONLY);
                }
            }
        }
    }
    let len_pk = static_nl_len_key(scope);
    let items_pk = static_nl_items_key(scope);
    let lenv = v8::Integer::new_from_unsigned(scope, len);
    let _ = nl.set_private(scope, len_pk, lenv.into());
    let _ = nl.set_private(scope, items_pk, items_copy.into());
    rv.set(nl.into());
});

fn radio_list_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _data: Local<'_, v8::Value>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let ctx = super::collections_api::get_coll_ctx(scope)?;
    let st = store_slot(scope, ctx, this.into())?;
    let kk = istr(scope, b"kind");
    if st
        .get(scope, kk.into())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "radio")
    {
        slot_arr(scope, st)
    } else {
        None
    }
}

// Non-void V8 Fast API registration for `NodeList.prototype.length` is
// intentionally omitted: V8 152 aborts (`Builtin::kAbort(kUnsupportedDeopt)`)
// on lazy deopt after any non-void Fast API call whose slow path invokes JS
// (`live_nl_items -> getAttribute`).
webidl_cb!(fn cb_static_nl_len(scope, args, mut rv) {
    let this = args.this();
    if let Some(len) = super::live_collections::live_nodelist_len(scope, this) {
        rv.set_uint32(len);
        return;
    }
    let len_pk = static_nl_len_key(scope);
    if let Some(v) = this.get_private(scope, len_pk)
        && v.is_uint32() {
            rv.set(v);
            return;
        }
    if let Some(arr) = radio_list_arr(scope, args.data(), this) {
        rv.set_uint32(arr.length());
        return;
    }
    illegal_invocation(scope);
});

webidl_cb!(fn cb_static_nl_item(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let is_live = super::live_collections::live_nodelist_len(scope, this).is_some();
    let items_pk = static_nl_items_key(scope);
    let items_opt = this.get_private(scope, items_pk).and_then(as_arr);
    let radio_opt = if !is_live && items_opt.is_none() {
        radio_list_arr(scope, args.data(), this)
    } else {
        None
    };
    if !is_live && items_opt.is_none() && radio_opt.is_none() {
        illegal_invocation(scope);
        return None;
    }
    const PRE: &str = "Failed to execute 'item' on 'NodeList'";
    if !require_args(scope, args.length(), 1, PRE) {
        return None;
    }
    let idx_f = unsigned_long(scope, args.get(0), PRE)?;
    let idx = idx_f as u32;
    if let Some(items) = items_opt.or(radio_opt) {
        if idx < items.length()
            && let Some(v) = items.get_index(scope, idx)
                && !v.is_null_or_undefined() {
                    rv.set(v);
                    return None;
                }
        rv.set_null();
        return None;
    }
    if let Some(v) = this.get_index(scope, idx)
        && !v.is_null_or_undefined() {
            rv.set(v);
            return None;
        }
    rv.set_null();
});

pub(crate) fn install_static_nodelist_hardening<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let nk = istr(scope, b"NodeList");
    let pk = istr(scope, b"prototype");
    if let Some(nlp) = global
        .get(scope, nk.into())
        .and_then(as_obj)
        .and_then(|c| c.get(scope, pk.into()))
        .and_then(as_obj)
    {
        if let Some(gf) = make_native_fn(scope, cb_static_nl_len, "get length", 0, None) {
            let lk: Local<Name> = istr(scope, b"length").into();
            define_accessor(scope, &h, nlp, lk, Some(gf), None, true, true);
        }
        define_method_on(scope, nlp, "item", 1, cb_static_nl_item, None);
    }
    if let Some(mk) = make_native_fn(scope, cb_static_nl_make, "_nodeList", 1, None) {
        let k: Local<Name> = istr(scope, b"_nodeList").into();
        let _ = global.define_own_property(scope, k, mk.into(), PropertyAttribute::DONT_ENUM);
        push_hide_list(scope, global, "_nodeList");
        priv_set(scope, global, b"diting#g:mkNodeList", mk.into());
    }
}

// ---------------------------------------------------------------------------
// HTMLOptionsCollection, RadioNodeList & HTMLFormControlsCollection callbacks
// ---------------------------------------------------------------------------

webidl_cb!(pub(crate) fn cb_opt_len_set(scope, args) -> Option<()> {
    let Some(ctx) = super::collections_api::get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return None;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return None;
    };
    let n_f = unsigned_long(
        scope,
        args.get(0),
        "Failed to set the 'length' property on 'HTMLOptionsCollection'",
    )?;
    let n = n_f as u32;
    let ok = istr(scope, b"owner");
    let sel_opt = st.get(scope, ok.into()).and_then(as_obj);
    let native_opt_nids = sel_opt
        .and_then(|sel| crate::dom_wrapper::dom_node_nid(scope, sel))
        .and_then(|pnid| {
            crate::dom_direct::with_dom_tree_ref(scope, |d| {
                (
                    pnid,
                    crate::webidl::html::html_select_bulk::select_option_nids_tree(d.tree(), pnid),
                )
            })
        });
    if let (Some(sel), Some((pnid, opt_nids))) = (sel_opt, native_opt_nids) {
        let cur = opt_nids.len() as u32;
        if n < cur {
            let tail = &opt_nids[n as usize..];
            crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                crate::webidl::html::html_select_bulk::bulk_remove_nodes_tree(d.tree(), tail)
            });
            crate::dom_wrapper::wrapper_demote_subtrees(scope, tail);
            let global = scope.get_current_context().global(scope);
            crate::webidl::core::bootstrap::bump_mutation_epoch(scope, global);
            crate::webidl::html::html_controls_sel::select_ask_for_reset(scope, global, sel);
        } else if n > cur {
            if n > 100_000 {
                return None;
            }
            crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                crate::webidl::html::html_select_bulk::bulk_append_empty_options_tree(
                    d.tree(),
                    pnid,
                    n - cur,
                )
            });
            let global = scope.get_current_context().global(scope);
            crate::webidl::core::bootstrap::bump_mutation_epoch(scope, global);
            crate::webidl::html::html_controls_sel::select_ask_for_reset(scope, global, sel);
        }
        return None;
    }
    let arr = slot_arr(scope, st)?;
    let cur = arr.length();
    if n < cur {
        let pnk = istr(scope, b"parentNode");
        for i in (n..cur).rev() {
            if let Some(o) = idx_obj(scope, arr, i)
                && let Some(p) = o.get(scope, pnk.into()).and_then(as_obj) {
                    let _ = call_method(scope, p, "removeChild", &[o.into()]);
                }
        }
        let lk = istr(scope, b"length");
        let _ = arr.set(
            scope,
            lk.into(),
            v8::Integer::new_from_unsigned(scope, n).into(),
        );
        if let Some(sel) = sel_opt {
            let global = scope.get_current_context().global(scope);
            crate::webidl::html::html_controls_sel::select_ask_for_reset(scope, global, sel);
        }
    } else if n > cur {
        if n > 100_000 {
            return None;
        }
        let sel = sel_opt?;
        let odk = istr(scope, b"ownerDocument");
        let doc = sel.get(scope, odk.into()).and_then(as_obj)?;
        let opt_tag: Local<v8::Value> = istr(scope, b"option").into();
        for i in cur..n {
            if let Some(o) = call_method(scope, doc, "createElement", &[opt_tag]) {
                let _ = call_method(scope, sel, "appendChild", &[o]);
                arr.set_index(scope, i, o);
            }
        }
        let global = scope.get_current_context().global(scope);
        crate::webidl::html::html_controls_sel::select_ask_for_reset(scope, global, sel);
    }
});

webidl_cb!(pub(crate) fn cb_opt_sel_get(scope, args, mut rv) {
    let Some(ctx) = super::collections_api::get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    let ok = istr(scope, b"owner");
    let sik = istr(scope, b"selectedIndex");
    rv_opt(&mut rv, st
        .get(scope, ok.into())
        .and_then(as_obj)
        .and_then(|sel| sel.get(scope, sik.into())));
});

webidl_cb!(pub(crate) fn cb_opt_sel_set(scope, args) {
    let Some(ctx) = super::collections_api::get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    let ok = istr(scope, b"owner");
    let sik = istr(scope, b"selectedIndex");
    if let Some(sel) = st.get(scope, ok.into()).and_then(as_obj) {
        let _ = sel.set(scope, sik.into(), args.get(0));
    }
});

webidl_cb!(pub(crate) fn cb_opt_add(scope, args) {
    let Some(ctx) = super::collections_api::get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'add' on 'HTMLOptionsCollection'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let ok = istr(scope, b"owner");
    if let Some(sel) = st.get(scope, ok.into()).and_then(as_obj) {
        let before: Local<v8::Value> = if args.length() < 2 || args.get(1).is_undefined() {
            v8::null(scope).into()
        } else {
            args.get(1)
        };
        let _ = call_method(scope, sel, "add", &[args.get(0), before]);
    }
});

webidl_cb!(pub(crate) fn cb_opt_remove(scope, args) {
    let Some(ctx) = super::collections_api::get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'remove' on 'HTMLOptionsCollection'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(n) = args.get(0).int32_value(scope) else {
        return;
    };
    if n < 0 {
        return;
    }
    if let Some(arr) = slot_arr(scope, st)
        && let Some(o) = idx_obj(scope, arr, n as u32) {
            let pnk = istr(scope, b"parentNode");
            if let Some(p) = o.get(scope, pnk.into()).and_then(as_obj) {
                let _ = call_method(scope, p, "removeChild", &[o.into()]);
            }
        }
});

fn is_radio_input(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> bool {
    let lk = istr(scope, b"localName");
    let tk = istr(scope, b"type");
    el.get(scope, lk.into())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "input")
        && el
            .get(scope, tk.into())
            .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("radio"))
}

webidl_cb!(pub(crate) fn cb_radio_val_get(scope, args, mut rv) {
    let Some(items) = priv_get(scope, args.this(), PRIV_COLL_RADIOS).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let ck = istr(scope, b"checked");
    let vk = istr(scope, b"value");
    for i in 0..items.length() {
        if let Some(el) = idx_obj(scope, items, i)
            && is_radio_input(scope, el)
                && el
                    .get(scope, ck.into())
                    .is_some_and(|v| v.boolean_value(scope))
                && let Some(v) = el.get(scope, vk.into()) {
                    rv.set(v);
                    return;
                }
    }
    rv.set(v8::String::empty(scope).into());
});

webidl_cb!(pub(crate) fn cb_radio_val_set(scope, args) {
    let Some(items) = priv_get(scope, args.this(), PRIV_COLL_RADIOS).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let Some(want) = dom_string(
        scope,
        args.get(0),
        "Failed to set the 'value' property on 'RadioNodeList'",
    ) else {
        return;
    };
    let vk = istr(scope, b"value");
    let ck = istr(scope, b"checked");
    for i in 0..items.length() {
        if let Some(el) = idx_obj(scope, items, i)
            && is_radio_input(scope, el)
                && el
                    .get(scope, vk.into())
                    .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == want)
            {
                let _ = el.set(scope, ck.into(), v8::Boolean::new(scope, true).into());
                return;
            }
    }
});

use crate::realm_state::CtrlNidEntry;

enum FastHit {
    Zero,
    One(u32),
    Many(Vec<u32>),
}

#[inline]
fn scan_ctrl_nids(scope: &v8::PinScope<'_, '_>, nids: &[i32], name: &str) -> Option<FastHit> {
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let mut first: Option<u32> = None;
        let mut many: Vec<u32> = Vec::new();
        for (i, &nid) in nids.iter().enumerate() {
            if nid < 0 {
                continue;
            }
            let Some(node) = rv.get(diting_dom::NodeId::new(nid as u32)) else {
                continue;
            };
            let diting_dom::NodeData::Element {
                name: el_qn, attrs, ..
            } = &node.data
            else {
                continue;
            };
            let is_html = el_qn.ns == diting_dom::diting_html5ever::ns!(html);
            let matched = attrs.iter().any(|a| {
                a.name.ns.is_empty()
                    && a.value == name
                    && (a.name.local.as_str() == "id"
                        || (is_html && a.name.local.as_str() == "name"))
            });
            if matched {
                let idx = i as u32;
                if let Some(f) = first {
                    if many.is_empty() {
                        many.push(f);
                    }
                    many.push(idx);
                } else {
                    first = Some(idx);
                }
            }
        }
        if !many.is_empty() {
            FastHit::Many(many)
        } else if let Some(f) = first {
            FastHit::One(f)
        } else {
            FastHit::Zero
        }
    })
}

#[inline]
fn finish_fast_hit<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    st: Local<'_, v8::Object>,
    arr: Local<'_, v8::Array>,
    name: &str,
    hit: FastHit,
) -> Option<Local<'s, v8::Value>> {
    match hit {
        FastHit::Zero => None,
        FastHit::One(idx) => arr.get_index(scope, idx),
        FastHit::Many(idxs) => {
            let ok = istr(scope, b"owner");
            let owner = st.get(scope, ok.into());
            let sub = v8::Array::new(scope, idxs.len() as i32);
            for (pos, idx) in idxs.into_iter().enumerate() {
                if let Some(v) = arr.get_index(scope, idx) {
                    sub.set_index(scope, pos as u32, v);
                }
            }
            lookup_controls(scope, ctx, owner, sub, name)
        }
    }
}

/// Pure-Rust `DomTree` fast scan for `HTMLFormControlsCollection.prototype.namedItem`
/// avoiding per-element V8 `id` / `namespaceURI` / `getAttribute("name")` re-entrances
/// and heap `String` allocations. Caches the control NID list per
/// `(tree_id, owner_nid, dom_epoch, js_epoch, coll_ver, len)` so repeat lookups
/// skip `arr.get_index` loops too. Falls back cleanly to `lookup_controls` when
/// surrogate attributes exist or any element lacks a backing `DomTree` node ID.
fn lookup_controls_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    st: Local<'_, v8::Object>,
    arr: Local<'_, v8::Array>,
    name: &str,
    stamp: Option<(u64, u64, i32)>,
) -> Option<Local<'s, v8::Value>> {
    let len = arr.length();
    if name.is_empty() || len == 0 {
        return None;
    }
    if !crate::dom_wrapper::has_surrogate_attrs(scope) {
        let cache_key = stamp.and_then(|(d, j, c)| {
            let tid = crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.0.tree_id())?;
            let ok = istr(scope, b"owner");
            let owner = st.get(scope, ok.into()).and_then(as_obj)?;
            let owner_nid = crate::dom_wrapper::dom_node_nid_and_brand_fast(owner)
                .map(|(n, _)| n)
                .or_else(|| crate::dom_wrapper::dom_node_nid(scope, owner))
                .filter(|&n| n >= 0)?;
            Some((tid, owner_nid, d, j, c, len))
        });
        if let Some(key) = cache_key {
            let cached_hit = crate::realm_state::with_active_realm_ref(scope, |st| {
                let cache = st.ctrl_nid_cache.borrow();
                cache
                    .entries
                    .iter()
                    .flatten()
                    .find(|e| e.key == key)
                    .and_then(|e| scan_ctrl_nids(scope, &e.nids, name))
            })
            .flatten();
            if let Some(hit) = cached_hit {
                return finish_fast_hit(scope, ctx, st, arr, name, hit);
            }
        }
        let len_u = len as usize;
        let mut stack_nids = [0i32; 64];
        let mut heap_nids: Vec<i32> = Vec::new();
        let nids: &mut [i32] = if len_u <= stack_nids.len() {
            &mut stack_nids[..len_u]
        } else {
            heap_nids.resize(len_u, 0);
            &mut heap_nids
        };
        let mut all_native = true;
        for (i, slot) in nids.iter_mut().enumerate() {
            let Some(el_v) = arr.get_index(scope, i as u32) else {
                *slot = -1;
                continue;
            };
            let Some(el) = as_obj(el_v) else {
                *slot = -1;
                continue;
            };
            if let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
                .map(|(n, _)| n)
                .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
                .filter(|&n| n >= 0)
            {
                *slot = nid;
            } else {
                all_native = false;
                break;
            }
        }
        if all_native {
            let hit = scan_ctrl_nids(scope, nids, name);
            if let Some(key) = cache_key {
                let stored = if len_u <= stack_nids.len() {
                    stack_nids[..len_u].to_vec()
                } else {
                    heap_nids
                };
                let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
                    let mut cache = st.ctrl_nid_cache.borrow_mut();
                    let slot = cache.next & 3;
                    cache.next = cache.next.wrapping_add(1);
                    cache.entries[slot] = Some(CtrlNidEntry { key, nids: stored });
                });
            }
            if let Some(hit) = hit {
                return finish_fast_hit(scope, ctx, st, arr, name, hit);
            }
        }
    }
    let ok = istr(scope, b"owner");
    let owner = st.get(scope, ok.into());
    lookup_controls(scope, ctx, owner, arr, name)
}

pub(crate) fn make_form_radio_list_from_nids<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    name: &str,
    nids: &[i32],
) -> Option<Local<'s, v8::Value>> {
    let ctx = super::collections_api::get_coll_ctx(scope)?;
    let sub = v8::Array::new(scope, nids.len() as i32);
    for (i, &nid) in nids.iter().enumerate() {
        let w = super::dom_wrap_sel::wrap_nid_fast(scope, global, nid);
        sub.set_index(scope, i as u32, w);
    }
    lookup_controls(scope, ctx, Some(owner.into()), sub, name)
}

fn try_form_elements_named_item_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    st: Local<'_, v8::Object>,
    name: &str,
) -> Option<Option<Local<'s, v8::Value>>> {
    let spk = istr(scope, b"liveSpec");
    let spec = st.get(scope, spk.into()).and_then(as_obj)?;
    let kk = istr(scope, b"kind");
    let kind_v = spec.get(scope, kk.into())?;
    let kind_s = Local::<v8::String>::try_from(kind_v).ok()?;
    let mut kbuf = [0u8; 24];
    if crate::dom_wrapper::v8_str_ascii_fast(scope, kind_s, &mut kbuf) != Some("formElements") {
        return None;
    }
    let ok = istr(scope, b"owner");
    let owner = st.get(scope, ok.into()).and_then(as_obj)?;
    let fnid = crate::dom_wrapper::dom_node_nid_unwrapped(scope, owner)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, owner))
        .filter(|&n| n >= 0)?;
    let hit = crate::webidl::html::htmlelem_form_iframe::form_named_control_hit_fast(
        scope, global, fnid, name,
    )?;
    match hit {
        None => Some(None),
        Some(crate::webidl::html::htmlelem_form_iframe::FormNamedHit::One(nid)) => {
            Some(Some(super::dom_wrap_sel::wrap_nid_fast(scope, global, nid)))
        }
        Some(crate::webidl::html::htmlelem_form_iframe::FormNamedHit::Many(nids)) => {
            let sub = v8::Array::new(scope, nids.len() as i32);
            for (i, nid) in nids.into_iter().enumerate() {
                let w = super::dom_wrap_sel::wrap_nid_fast(scope, global, nid);
                sub.set_index(scope, i as u32, w);
            }
            Some(lookup_controls(scope, ctx, Some(owner.into()), sub, name))
        }
    }
}

webidl_cb!(pub(crate) fn cb_ctrl_named_item(scope, args, mut rv) {
    let Some(ctx) = super::collections_api::get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'namedItem' on 'HTMLFormControlsCollection'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let arg0 = args.get(0);
    let mut name_buf = [0u8; 64];
    let owned_name: String;
    let name: &str = if let Ok(s) = Local::<v8::String>::try_from(arg0) {
        if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut name_buf) {
            ascii
        } else {
            owned_name = s.to_rust_string_lossy(scope);
            &owned_name
        }
    } else {
        let Some(s) = dom_string(scope, arg0, PRE) else {
            return;
        };
        owned_name = s;
        &owned_name
    };
    if name.is_empty() {
        rv.set_null();
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(direct) = try_form_elements_named_item_direct(scope, global, ctx, st, name) {
        rv.set(direct.unwrap_or_else(|| v8::null(scope).into()));
        return;
    }
    let stamp = super::live_collections::live_cache_stamp_raw(scope, global);
    let arr = stamp
        .and_then(|(d, j, c)| {
            super::live_collections::read_cached_array(scope, st, (d as f64, j as f64, c))
        })
        .or_else(|| slot_arr(scope, st));
    let hit = arr.and_then(|a| lookup_controls_fast(scope, ctx, st, a, name, stamp));
    rv.set(hit.unwrap_or_else(|| v8::null(scope).into()));
});

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use diting_dom::DomTree;
    use diting_runtime::vm::Vm;

    use crate::layout_host::{
        DomFallbackBoxGeom, DomFontCssRule, DomInnerTextStyle, DomIoStyleProps, DomSyncedFontFace,
        LayoutStyleHost, RegisteredPropReply, WritePlacement,
    };

    struct NoopLayoutHost;
    impl LayoutStyleHost for NoopLayoutHost {
        fn scroll_pos(&self, _: i32, _: bool) -> (f64, f64) {
            (0.0, 0.0)
        }
        fn set_scroll_axis(&self, _: i32, _: bool, _: bool, _: f64) -> bool {
            false
        }
        fn has_layout_observers(&self) -> bool {
            false
        }
        fn invalidate_layout(&self, _: bool) {}
        fn invalidate_attr_layout(&self, _: i32, _: &str, _: Option<&str>, _: Option<&str>) {}
        fn csp_meta(&self, _: Option<&str>) -> bool {
            false
        }
        fn set_viewport(&self, _: f32, _: f32) {}
        fn set_media_env(&self, _: Vec<(String, String)>, _: bool) {}
        fn document_base_url(&self) -> String {
            "https://example.test/".to_string()
        }
        fn document_write(&self, _: Option<&str>) -> Vec<WritePlacement> {
            Vec::new()
        }
        fn computed_style_prop(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn computed_style_entries(&self, _: i32, _: &str) -> Option<Vec<(String, String)>> {
            None
        }
        fn io_style_props(&self, _: i32) -> Option<DomIoStyleProps> {
            None
        }
        fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
            String::new()
        }
        fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
            Vec::new()
        }
        fn registered_prop_query(&self, _: Option<&str>) -> RegisteredPropReply {
            RegisteredPropReply::Entries(Vec::new())
        }
        fn css_zoom(&self, _: i32) -> f64 {
            1.0
        }
        fn anim_candidate_selectors(&self) -> Option<(String, String)> {
            None
        }
        fn add_css_transition(&self, _: i32, _: &str, _: &str, _: &str, _: f64, _: f64, _: &str) {}
        fn layout_rect(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 4]> {
            None
        }
        fn local_geom(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 10]> {
            None
        }
        fn iframe_host_geom(&self, _: i32, _: &str) -> Option<[f64; 15]> {
            None
        }
        fn client_offset_geom(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
            None
        }
        fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
            Some((1280.0, 720.0))
        }
        fn fallback_box_geom(&self, _: i32, _: bool) -> DomFallbackBoxGeom {
            DomFallbackBoxGeom::default()
        }
        fn is_viewport_fixed(&self, _: i32) -> bool {
            false
        }
        fn is_scroll_container(&self, _: i32, _: &str) -> bool {
            false
        }
        fn scrollbar_hit(&self, _: i32, _: f32, _: f32, _: &str) -> Option<(u8, f64)> {
            None
        }
        fn text_elem_rects(&self, _: bool, _: i32, _: u32, _: u32) -> Option<Vec<[f64; 4]>> {
            None
        }
        fn paint_order(&self) -> Vec<i32> {
            Vec::new()
        }
        fn event_offset(&self, _: i32, _: f32, _: f32) -> Option<[f64; 2]> {
            None
        }
        fn observer_geom_stamp(&self) -> String {
            "0".to_string()
        }
        fn inner_text(&self, _: i32) -> Option<String> {
            None
        }
        fn inner_text_style(&self, _: i32) -> Option<DomInnerTextStyle> {
            None
        }
        fn font_validate(&self, _: u64, _: &str) -> bool {
            false
        }
        fn font_sync(&self, _: u32, _: Vec<DomSyncedFontFace>) {}
        fn font_css_rules(&self, _: u32, _: &str) -> Vec<DomFontCssRule> {
            Vec::new()
        }
    }

    fn boot_vm() -> Vm {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        crate::set_layout_host(&mut vm, Rc::new(NoopLayoutHost));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::native::install(scope, g);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
            crate::webidl::dom::domcore_move_before::install_domcore_overrides(scope, g);
            crate::webidl::run_diting_init(scope, g, true);
        });
        vm
    }

    #[test]
    fn ctrl_named_item_fast_path_handles_miss_single_select_radio_and_invalidation() {
        let mut vm = boot_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    const form = document.createElement('form');
                    const i1 = document.createElement('input');
                    i1.id = 'userId';
                    const i2 = document.createElement('input');
                    i2.name = 'email';
                    const sel = document.createElement('select');
                    sel.name = 'region';
                    const r1 = document.createElement('input');
                    r1.type = 'radio'; r1.name = 'tier'; r1.value = 'a';
                    const r2 = document.createElement('input');
                    r2.type = 'radio'; r2.name = 'tier'; r2.value = 'b'; r2.checked = true;
                    form.append(i1, i2, sel, r1, r2);
                    document.body.appendChild(form);

                    const els = form.elements;
                    if (els.namedItem('') !== null) throw new Error('empty must be null');
                    if (els.namedItem('missing') !== null) throw new Error('miss 1');
                    // Second call exercises cached NID list.
                    if (els.namedItem('missing') !== null) throw new Error('miss 2');
                    if (els.namedItem('userId') !== i1) throw new Error('id hit');
                    if (els.namedItem('email') !== i2) throw new Error('name hit');
                    if (els.namedItem('region') !== sel) throw new Error('select proxy hit');
                    const rl1 = els.namedItem('tier');
                    const rl2 = els.namedItem('tier');
                    if (!(rl1 instanceof RadioNodeList)) throw new Error('expected RadioNodeList');
                    if (rl1 !== rl2) throw new Error('RadioNodeList cache identity');
                    if (rl1.length !== 2 || rl1.value !== 'b') throw new Error('radio value');

                    // Mutate form controls and confirm NID cache invalidates cleanly.
                    const i3 = document.createElement('input');
                    i3.name = 'added';
                    form.appendChild(i3);
                    if (els.namedItem('added') !== i3) throw new Error('post-append hit');
                    i2.setAttribute('name', 'email2');
                    if (els.namedItem('email') !== null) throw new Error('old name must miss');
                    if (els.namedItem('email2') !== i2) throw new Error('renamed hit');
                    return 'ok';
                })()
                "#,
            )
            .expect("eval succeeded");
        assert_eq!(res, "ok");
    }

    #[test]
    fn wave15b_form_select_input_selection_parity_and_bench() {
        let mut vm = boot_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    // 1. Form proxy named/indexed/img/form="id"/pastNamesMap/image-input exclusion
                    const form = document.createElement('form');
                    form.id = 'mainForm';
                    const inpSame = document.createElement('input');
                    inpSame.id = 'dup'; inpSame.name = 'dup';
                    const inpImg = document.createElement('input');
                    inpImg.type = 'image'; inpImg.name = 'imgBtn';
                    const img = document.createElement('img');
                    img.name = 'logo';
                    const r1 = document.createElement('input');
                    r1.type = 'radio'; r1.name = 'choice'; r1.value = '1';
                    const r2 = document.createElement('input');
                    r2.type = 'radio'; r2.name = 'choice'; r2.value = '2'; r2.checked = true;
                    form.append(inpSame, inpImg, img, r1, r2);
                    const extInp = document.createElement('input');
                    extInp.setAttribute('form', 'mainForm');
                    extInp.name = 'outside';
                    document.body.append(form, extInp);

                    if (form.dup !== inpSame) throw new Error('id===name must return element, not RadioNodeList');
                    if (form.imgBtn !== undefined) throw new Error('input[type=image] excluded');
                    if (form.logo !== img) throw new Error('form img lookup failed');
                    if (form.outside !== extInp) throw new Error('form="id" lookup failed');
                    if (form[0] !== inpSame || form.length !== 4) throw new Error('form indexed/length=' + form.length);
                    if (!(form.choice instanceof RadioNodeList) || form.choice.value !== '2') throw new Error('form radio');
                    // Past names map
                    inpSame.name = 'renamed'; inpSame.id = 'renamed';
                    if (form.dup !== inpSame || form.renamed !== inpSame) throw new Error('pastNamesMap broken');
                    // Expando + built-in miss
                    form.customFlag = 123;
                    if (form.customFlag !== 123 || form.tagName !== 'FORM') throw new Error('form expando/builtin');

                    // 2. Select value / selectedIndex / option.selected / expando without <selectedcontent>
                    const sel = document.createElement('select');
                    for (let i = 0; i < 6; i++) {
                        const o = document.createElement('option');
                        o.value = 'v' + i;
                        o.textContent = 'Opt ' + i;
                        sel.appendChild(o);
                    }
                    document.body.appendChild(sel);
                    if (sel.selectedIndex !== 0 || sel.value !== 'v0') throw new Error('select init');
                    sel.selectedIndex = 3;
                    if (sel.selectedIndex !== 3 || sel.value !== 'v3' || !sel.options[3].selected || sel.options[0].selected) {
                        throw new Error('select selectedIndex set');
                    }
                    sel.value = 'v5';
                    if (sel.selectedIndex !== 5 || sel.value !== 'v5' || !sel.options[5].selected) {
                        throw new Error('select value set');
                    }
                    sel.options[1].selected = true;
                    if (sel.selectedIndex !== 1 || sel.value !== 'v1' || sel.options[5].selected) {
                        throw new Error('option.selected set');
                    }
                    sel.expandoProp = 'ok';
                    if (sel.expandoProp !== 'ok') throw new Error('select expando');

                    // 3. Input value / checked (direct + React descriptor.call) + selectionStart/End
                    const txt = document.createElement('input');
                    txt.type = 'text';
                    const cb = document.createElement('input');
                    cb.type = 'checkbox';
                    document.body.append(txt, cb);
                    const valDesc = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value');
                    const chkDesc = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'checked');
                    valDesc.set.call(txt, 'hello world');
                    if (valDesc.get.call(txt) !== 'hello world') throw new Error('input value desc');
                    if (txt.selectionStart !== 11 || txt.selectionEnd !== 11) throw new Error('input sel auto-end');
                    txt.setSelectionRange(2, 7, 'forward');
                    if (txt.selectionStart !== 2 || txt.selectionEnd !== 7 || txt.selectionDirection !== 'forward') {
                        throw new Error('setSelectionRange');
                    }
                    valDesc.set.call(txt, 'a\nb\rc');
                    if (txt.value !== 'abc' || txt.selectionStart !== 3) throw new Error('newline strip');
                    for (let i = 0; i < 12000; i++) {
                        cb.checked = (i & 1) === 0;
                        if (cb.checked !== ((i & 1) === 0)) throw new Error('fast checked mismatch at ' + i);
                    }
                    chkDesc.set.call(cb, true);
                    if (chkDesc.get.call(cb) !== true) throw new Error('checked desc');

                    // 4. <selectedcontent> still syncs after fast path!
                    const sel2 = document.createElement('select');
                    const sc = document.createElement('selectedcontent');
                    const oa = document.createElement('option'); oa.value = 'a'; oa.textContent = 'Alpha';
                    const ob = document.createElement('option'); ob.value = 'b'; ob.textContent = 'Beta';
                    sel2.append(sc, oa, ob);
                    document.body.appendChild(sel2);
                    sel2.value = 'b';
                    if (sc.textContent !== 'Beta') throw new Error('selectedcontent sync failed: ' + sc.textContent);
                    sel2.selectedIndex = 0;
                    if (sc.textContent !== 'Alpha') throw new Error('selectedcontent idx failed: ' + sc.textContent);
                    return 'ok';
                })()
                "#,
            )
            .expect("eval succeeded");
        assert_eq!(res, "ok");

        // Micro-benchmarks for select, form named/miss lookups, input value/checked, selectionStart/End
        let t0 = std::time::Instant::now();
        let b = vm
            .eval_string(
                r#"
                (() => {
                    const form = document.querySelector('#mainForm');
                    const sel = document.querySelector('select');
                    const txt = document.createElement('input');
                    const cb = document.createElement('input');
                    cb.type = 'checkbox';
                    document.body.append(txt, cb);
                    let acc = 0;
                    for (let i = 0; i < 5000; i++) {
                        sel.selectedIndex = i % 6;
                        sel.value = 'v' + ((i + 1) % 6);
                        acc += sel.selectedIndex;
                        if (form.renamed) acc++;
                        if (form.tagName === 'FORM') acc++;
                        if (form.elements.namedItem('outside')) acc++;
                        txt.value = 'todo-' + (i & 31);
                        acc += txt.selectionStart + txt.selectionEnd;
                        cb.checked = (i & 1) === 0;
                        if (cb.checked) acc++;
                    }
                    return acc > 0 ? 'ok' : 'bad';
                })()
                "#,
            )
            .expect("bench eval succeeded");
        let dt = t0.elapsed();
        assert_eq!(b, "ok");
        eprintln!("wave15b_form_select_input_sel_5k: elapsed={dt:?}");
    }

    #[test]
    fn wpt_c_labels_live_and_dirty_id_index_no_refcell_borrow_panic() {
        let mut vm = boot_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    // 1. Live label attribute changes with dirty id_index
                    const label = document.createElement('label');
                    const input1 = document.createElement('input');
                    const input2 = document.createElement('input');
                    label.htmlFor = 'live-labels-1';
                    input1.id = 'live-labels-1';
                    input2.id = 'live-labels-2';
                    document.body.append(label, input1, input2);
                    const labels1 = input1.labels;
                    const labels2 = input2.labels;
                    if (labels1.length !== 1 || labels1[0] !== label) throw new Error('init1');
                    if (labels2.length !== 0) throw new Error('init2');
                    label.htmlFor = 'live-labels-2';
                    if (labels1.length !== 0 || labels2.length !== 1 || labels2[0] !== label) {
                        throw new Error('for-change');
                    }
                    input2.id = 'live-labels-3';
                    if (labels2.length !== 0) throw new Error('id-change');
                    input2.id = 'live-labels-2';
                    if (labels2.length !== 1 || labels2[0] !== label) throw new Error('id-restore');

                    // 2. Explicit label subtree removal & reinsertion
                    const box = document.createElement('div');
                    box.append(label);
                    document.body.append(box);
                    if (labels2.length !== 1) throw new Error('in-box');
                    box.remove();
                    if (labels2.length !== 0) throw new Error('after-remove');
                    document.body.append(box);
                    if (labels2.length !== 1 || labels2[0] !== label) throw new Error('after-reinsert');

                    // 3. Moving labeled element out of nested implicit labels (dirty id_index)
                    const lOuter = document.createElement('label');
                    const lInner = document.createElement('label');
                    const wrap = document.createElement('div');
                    const target = document.createElement('input');
                    target.id = 'moved-nested';
                    wrap.appendChild(target);
                    lInner.appendChild(wrap);
                    lOuter.appendChild(lInner);
                    const dst = document.createElement('div');
                    document.body.append(lOuter, dst);
                    const tLabels = target.labels;
                    if (tLabels.length !== 2) throw new Error('nested-before:' + tLabels.length);
                    dst.appendChild(wrap);
                    if (tLabels.length !== 0) throw new Error('nested-after:' + tLabels.length);
                    return 'ok';
                })()
                "#,
            )
            .expect("eval succeeded");
        assert_eq!(res, "ok");
    }

    #[test]
    fn wpt_c_input_selection_start_end_clamp_and_form_reset() {
        let mut vm = boot_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    // 1. Setting selectionStart >= length after fast .value write preserves selectionEnd
                    const el1 = document.createElement('input');
                    el1.type = 'text';
                    el1.value = 'abcdefghij';
                    el1.selectionStart = 300;
                    if (el1.selectionStart !== 10 || el1.selectionEnd !== 10) {
                        throw new Error('clamp-start:' + el1.selectionStart + ',' + el1.selectionEnd);
                    }

                    // 2. Setting selectionStart = 0 after fast .value write preserves selectionEnd = 10
                    const el2 = document.createElement('input');
                    el2.type = 'text';
                    el2.value = 'abcdefghij';
                    el2.selectionStart = 0;
                    if (el2.selectionStart !== 0 || el2.selectionEnd !== 10) {
                        throw new Error('start-0:' + el2.selectionStart + ',' + el2.selectionEnd);
                    }

                    // 3. Setting selectionEnd >= length after fast .value write preserves selectionStart = 10
                    const el3 = document.createElement('input');
                    el3.type = 'text';
                    el3.value = 'abcdefghij';
                    el3.selectionEnd = 300;
                    if (el3.selectionStart !== 10 || el3.selectionEnd !== 10) {
                        throw new Error('clamp-end:' + el3.selectionStart + ',' + el3.selectionEnd);
                    }

                    // 4. form.reset() flushes deferred input_sel_at_end before clearing live value
                    const form = document.createElement('form');
                    const finp = document.createElement('input');
                    finp.setAttribute('type', 'text');
                    finp.setAttribute('value', 'abc');
                    form.appendChild(finp);
                    document.body.appendChild(form);
                    finp.value = 'abcde';
                    if (finp.value.length !== 5) throw new Error('pre-reset');
                    form.reset();
                    if (finp.value.length !== 3 || finp.selectionStart !== 3 || finp.selectionEnd !== 3) {
                        throw new Error('post-reset:' + finp.value + ':' + finp.selectionStart + ',' + finp.selectionEnd);
                    }
                    return 'ok';
                })()
                "#,
            )
            .expect("eval succeeded");
        assert_eq!(res, "ok");
    }

    #[test]
    fn wpt_c_static_nodelist_own_readonly_indices_and_tampered_length() {
        let mut vm = boot_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    'use strict';
                    const root = document.createElement('div');
                    for (let i = 0; i < 100; i++) {
                        const sp = document.createElement('span');
                        sp.className = 'foo';
                        root.appendChild(sp);
                    }
                    document.body.appendChild(root);

                    // Empty, small (<=8), and large (100) static NodeLists
                    const empty = root.querySelectorAll('.none');
                    if (!(empty instanceof NodeList) || empty.length !== 0 || empty.item(0) !== null) {
                        throw new Error('empty-nl');
                    }
                    const nl = root.querySelectorAll('.foo');
                    if (!(nl instanceof NodeList) || nl.length !== 100) throw new Error('len-100');
                    const d0 = Object.getOwnPropertyDescriptor(nl, 0);
                    if (!d0 || d0.value !== nl[0] || d0.writable !== false || d0.enumerable !== true || d0.configurable !== true) {
                        throw new Error('desc-0:' + JSON.stringify(d0));
                    }
                    let threw = false;
                    try { nl[0] = null; } catch (e) { threw = e instanceof TypeError; }
                    if (!threw || nl[0] !== nl.item(0)) throw new Error('readonly-0');

                    // Live childNodes.length still uses fast packed NodeList path
                    if (root.childNodes.length !== 100) throw new Error('live-cn-len');

                    // Array.prototype.indexOf + all 3 length-tamper shapes
                    const el50 = nl[50];
                    if (Array.prototype.indexOf.call(nl, el50) !== 50) throw new Error('idx-50');

                    const nl1 = root.querySelectorAll('.foo');
                    Object.defineProperty(nl1, 'length', { get() { return 10; } });
                    if (Array.prototype.indexOf.call(nl1, nl1[50]) !== -1) throw new Error('tamper-own');
                    if (nl1.item(50) !== nl1[50]) throw new Error('item-50-tamper-own');

                    const nl2 = root.querySelectorAll('.foo');
                    Object.setPrototypeOf(nl2, { get length() { return 10; } });
                    if (Array.prototype.indexOf.call(nl2, nl2[50]) !== -1) throw new Error('tamper-proto');

                    const origDesc = Object.getOwnPropertyDescriptor(NodeList.prototype, 'length');
                    try {
                        const nl3 = root.querySelectorAll('.foo');
                        Object.defineProperty(NodeList.prototype, 'length', { get() { return 10; } });
                        if (Array.prototype.indexOf.call(nl3, nl3[50]) !== -1) throw new Error('tamper-nlproto');
                    } finally {
                        Object.defineProperty(NodeList.prototype, 'length', origDesc);
                    }
                    return 'ok';
                })()
                "#,
            )
            .expect("eval succeeded");
        assert_eq!(res, "ok");
    }
}
