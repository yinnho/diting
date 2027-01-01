//! Teardown and GC-cycle scrubbing for disposed iframe child-realm prototype
//! mirrors and unloaded iframe documents.

use crate::dom_wrapper::{
    iframe_fast_doc_win, iframe_fast_has_win_free_ctor_proto, iframe_fast_is_clean_host_fn,
    iframe_fast_mark_doc_unloaded, iframe_fast_mark_realm_disposed, iframe_fast_proto_map_for_win,
    iframe_fast_record_clean_host_fn,
};
use crate::webidl::core::v8_util::{
    as_map, as_obj, idx_arr, idx_obj, idx_set, istr, priv_get, priv_get_arr, priv_get_obj,
    priv_key_bytes, priv_set, prop_bool, prop_fn, prop_obj, prop_str,
};
use crate::webidl::fetch::blob_form::get_prop;
use v8::{Local, PropertyAttribute};

use super::iframe_proto::{
    PRIV_CHILD_PROTO_MAP, PRIV_CHILD_PROTO_PACKS, PRIV_IFRAME_ROOT_WIN,
    PRIV_PROTO_HAS_WIN_FREE_CTOR, PRIV_WIN_FREE_CTOR, doc_realm_id, host_proto_of, win_realm_id,
};

/// Scrub framework/script prototype patches (such as Angular `zone.js` wrapping
/// `EventTarget.prototype.addEventListener` or defining `__zone_symbol__*`)
/// whose data value or getter/setter belongs to the dying iframe. Restores
/// `host_proto`'s canonical descriptor for overridden built-in keys and deletes
/// expando keys, breaking unbreakable `proto_map -> cp -> closure -> child_ctx`
/// GC cycles while preserving untouched host descriptors and primitive expandos.
struct ScrubCtx<'s> {
    obj_ctor: Local<'s, v8::Object>,
    define_prop: Option<Local<'s, v8::Function>>,
    top_ctx_opt: Option<Local<'s, v8::Context>>,
    k_ctor: Local<'s, v8::String>,
    k_value: Local<'s, v8::String>,
    k_get: Local<'s, v8::String>,
    k_set: Local<'s, v8::String>,
    k_writable: Local<'s, v8::String>,
    k_enum: Local<'s, v8::String>,
    k_cfg: Local<'s, v8::String>,
    pk_fn_realm_win: Local<'s, v8::Private>,
    pk_disposed: Local<'s, v8::Private>,
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn desc_val_retains_dying_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    sc: &ScrubCtx<'_>,
    fv: Local<'_, v8::Value>,
    win: Local<'_, v8::Object>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    rid: u32,
) -> bool {
    let Some(fv_obj) = as_obj(fv) else {
        return false;
    };
    if iframe_fast_is_clean_host_fn(scope, fv_obj) {
        return false;
    }
    if fv_obj.is_function() && !fv_obj.is_proxy() {
        let cctx = fv_obj.get_creation_context(scope);
        if child_ctx_opt.is_some_and(|cc| cctx.is_some_and(|c| c == cc)) {
            return true;
        }
        if sc
            .top_ctx_opt
            .is_some_and(|tcx| cctx.is_some_and(|c| c == tcx))
        {
            let Some(rw_obj) = fv_obj
                .get_private(scope, sc.pk_fn_realm_win)
                .filter(|v| !v.is_undefined())
                .and_then(as_obj)
            else {
                iframe_fast_record_clean_host_fn(scope, fv_obj);
                return false;
            };
            return rw_obj.strict_equals(win.into())
                || rw_obj
                    .get_private(scope, sc.pk_disposed)
                    .is_some_and(|v| !v.is_undefined() && v.boolean_value(scope));
        }
    }
    super::iframe_cleanup::is_val_from_iframe(scope, top_global, fv, Some(win), child_ctx_opt)
        || old_doc_opt.is_some_and(|d| fv_obj.strict_equals(d.into()))
        || (rid != 0
            && crate::dom_wrapper::dom_node_nid(scope, fv_obj)
                .filter(|&n| n >= 0)
                .is_some_and(|nid| crate::dom_wrapper::node_creation_realm(scope, nid) == rid))
}

#[allow(clippy::too_many_arguments)]
fn scrub_child_proto_iframe_props(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    sc: &ScrubCtx<'_>,
    cp: Local<'_, v8::Object>,
    host_proto_opt: Option<Local<'_, v8::Object>>,
    win: Local<'_, v8::Object>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    rid: u32,
) {
    let Some(keys) = cp.get_own_property_names(
        scope,
        v8::GetPropertyNamesArgs {
            property_filter: v8::PropertyFilter::ALL_PROPERTIES,
            ..Default::default()
        },
    ) else {
        return;
    };
    let n = keys.length();
    if n == 0 {
        return;
    }
    let check = |tc: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>| -> bool {
        v.is_object()
            && desc_val_retains_dying_iframe(
                tc,
                top_global,
                sc,
                v,
                win,
                child_ctx_opt,
                old_doc_opt,
                rid,
            )
    };
    v8::tc_scope!(let tc, scope);
    let mut to_delete: Vec<Local<v8::Value>> = Vec::new();
    for idx in 0..n {
        let Some(k) = keys.get_index(tc, idx) else {
            continue;
        };
        if k.strict_equals(sc.k_ctor.into()) {
            continue;
        }
        let Ok(k_name) = Local::<v8::Name>::try_from(k) else {
            continue;
        };
        let desc_opt = cp.get_own_property_descriptor(tc, k_name).and_then(as_obj);
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
            continue;
        }
        let Some(desc) = desc_opt else { continue };
        let retains = if let Some(gv) = desc.get(tc, sc.k_get.into())
            && !gv.is_undefined()
        {
            check(tc, gv)
                || desc
                    .get(tc, sc.k_set.into())
                    .is_some_and(|sv| check(tc, sv))
        } else if let Some(vv) = desc.get(tc, sc.k_value.into())
            && !vv.is_undefined()
        {
            check(tc, vv)
        } else {
            desc.get(tc, sc.k_set.into())
                .is_some_and(|sv| check(tc, sv))
        };
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
        }
        if !retains {
            continue;
        }
        let host_desc_opt = host_proto_opt.and_then(|hp| {
            let d = hp.get_own_property_descriptor(tc, k_name).and_then(as_obj);
            if tc.has_caught() {
                crate::webidl::core::v8_util::tc_reset_safe!(tc);
                None
            } else {
                d
            }
        });
        if let Some(hdesc) = host_desc_opt {
            let hget = hdesc.get(tc, sc.k_get.into());
            let hset = hdesc.get(tc, sc.k_set.into());
            let is_data =
                hget.is_none_or(|v| v.is_undefined()) && hset.is_none_or(|v| v.is_undefined());
            let mut restored = false;
            if is_data {
                if let Some(hval) = hdesc.get(tc, sc.k_value.into()) {
                    let mut attrs = PropertyAttribute::NONE;
                    if hdesc
                        .get(tc, sc.k_writable.into())
                        .is_some_and(|v| !v.boolean_value(tc))
                    {
                        attrs = attrs | PropertyAttribute::READ_ONLY;
                    }
                    if hdesc
                        .get(tc, sc.k_enum.into())
                        .is_some_and(|v| !v.boolean_value(tc))
                    {
                        attrs = attrs | PropertyAttribute::DONT_ENUM;
                    }
                    if hdesc
                        .get(tc, sc.k_cfg.into())
                        .is_some_and(|v| !v.boolean_value(tc))
                    {
                        attrs = attrs | PropertyAttribute::DONT_DELETE;
                    }
                    restored = cp.define_own_property(tc, k_name, hval, attrs) == Some(true);
                }
            } else {
                let undef: Local<v8::Value> = v8::undefined(tc).into();
                let mut pdesc = v8::PropertyDescriptor::new_from_get_set(
                    hget.unwrap_or(undef),
                    hset.unwrap_or(undef),
                );
                if let Some(ev) = hdesc.get(tc, sc.k_enum.into()) {
                    pdesc.set_enumerable(ev.boolean_value(tc));
                }
                if let Some(cv) = hdesc.get(tc, sc.k_cfg.into()) {
                    pdesc.set_configurable(cv.boolean_value(tc));
                }
                restored = cp.define_property(tc, k_name, &pdesc) == Some(true);
            }
            if !restored && let Some(def_fn) = sc.define_prop {
                let _ = def_fn.call(tc, sc.obj_ctor.into(), &[cp.into(), k, hdesc.into()]);
            }
        } else {
            to_delete.push(k);
        }
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
        }
    }
    for k in to_delete {
        let _ = cp.delete(tc, k);
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
        }
    }
}

/// Sever `child_ctx` and `win` retention from an unloaded `_IframeWindow`'s
/// child prototype mirror table while keeping intermediate `cp -> cp_super`
/// links and tagged `win`-free constructors intact. The `proto_map` itself is
/// detached from `win` and managed refcounted in `CreationRealmRegistry` so
/// never-wrapped nodes adopted after frame removal keep their creation-realm
/// prototype chain until freed by GC.
pub(crate) fn clear_child_proto_map(scope: &mut v8::PinScope<'_, '_>, win: Local<'_, v8::Object>) {
    let cur_g = scope.get_current_context().global(scope);
    let top_global =
        super::iframe_context::top_global_for_child_global(scope, cur_g).unwrap_or(cur_g);
    if !cur_g.strict_equals(top_global.into())
        && let Some(top_ctx) = top_global.get_creation_context(scope)
    {
        let top_scope = &mut v8::ContextScope::new(scope, top_ctx);
        clear_child_proto_map_in_top(top_scope, top_global, win);
        return;
    }
    clear_child_proto_map_in_top(scope, top_global, win);
}

fn clear_child_proto_map_in_top(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    let rid = win_realm_id(scope, win);
    let map_opt = iframe_fast_proto_map_for_win(scope, win)
        .or_else(|| priv_get(scope, win, PRIV_CHILD_PROTO_MAP).and_then(as_map));
    let nl: Local<v8::Value> = v8::null(scope).into();
    if let Some(map) = map_opt
        && map.size() > 0
    {
        let obj_ctor = prop_obj(scope, top_global, "Object");
        let top_obj_proto = obj_ctor.and_then(|c| get_prop(scope, c, "prototype"));
        let top_err_proto =
            prop_obj(scope, top_global, "Error").and_then(|c| get_prop(scope, c, "prototype"));
        let child_ctx_opt = super::iframe_context::existing_child_context_for_win(scope, win);
        let old_doc_opt = prop_obj(scope, win, "document");
        let ck = istr(scope, b"constructor");
        let scrub_ctx = obj_ctor.map(|oc| ScrubCtx {
            obj_ctor: oc,
            define_prop: prop_fn(scope, oc, "defineProperty"),
            top_ctx_opt: top_global.get_creation_context(scope),
            k_ctor: ck,
            k_value: istr(scope, b"value"),
            k_get: istr(scope, b"get"),
            k_set: istr(scope, b"set"),
            k_writable: istr(scope, b"writable"),
            k_enum: istr(scope, b"enumerable"),
            k_cfg: istr(scope, b"configurable"),
            pk_fn_realm_win: priv_key_bytes(scope, super::iframe_win_native::PRIV_FN_REALM_WIN),
            pk_disposed: priv_key_bytes(scope, super::iframe_context::PRIV_IFRAME_DISPOSED),
        });
        let kv = map.as_array(scope);
        v8::tc_scope!(let tc, scope);
        let mut i = 0u32;
        while i + 1 < kv.length() {
            let host_v = kv.get_index(tc, i);
            let cp_opt = idx_obj(tc, kv, i + 1);
            i += 2;
            let Some(cp) = cp_opt else {
                continue;
            };
            let host_proto_opt = host_v.and_then(as_obj);
            if let Some(cur_p) = cp.get_prototype(tc)
                && !cur_p.is_null_or_undefined()
                && !top_obj_proto.is_some_and(|op| cur_p.strict_equals(op))
                && !top_err_proto.is_some_and(|ep| cur_p.strict_equals(ep))
            {
                let parent_in_map = host_proto_of(tc, cur_p)
                    .and_then(|hp| map.get(tc, hp.into()))
                    .is_some_and(|mapped| mapped.strict_equals(cur_p));
                if !parent_in_map {
                    let is_err_root = host_proto_opt
                        .and_then(|ho| ho.get_prototype(tc))
                        .is_some_and(|hp| top_err_proto.is_some_and(|ep| hp.strict_equals(ep)));
                    let target_proto = if is_err_root {
                        top_err_proto.or(top_obj_proto).unwrap_or(nl)
                    } else {
                        top_obj_proto.unwrap_or(nl)
                    };
                    if !cur_p.strict_equals(target_proto) {
                        let _ = cp.set_prototype(tc, target_proto);
                        if tc.has_caught() {
                            crate::webidl::core::v8_util::tc_reset_safe!(tc);
                        }
                    }
                }
            }
            // Scrub BEFORE deleting `"constructor"` so `cp` stays in V8 fast mode
            // across `get_own_property_names` and descriptor restores (avoiding
            // `NameDictionary::IterationIndices` + `MigrateSlowToFast` thrashing).
            // If this `cp` is a live-used mirror of one of the 6 `win`-free
            // lazy constructors and `win.<Name>` wasn't read yet, trigger its
            // lazy getter now so `PRIV_WIN_FREE_CTOR` is stamped before scrub.
            let mut keep_ctor = iframe_fast_has_win_free_ctor_proto(tc, cp).unwrap_or_else(|| {
                priv_get(tc, cp, PRIV_PROTO_HAS_WIN_FREE_CTOR).is_some_and(|v| v.boolean_value(tc))
            });
            if !keep_ctor && let Some(hp) = host_proto_opt {
                for cname in [
                    b"DOMException" as &[u8],
                    b"MessageEvent",
                    b"Blob",
                    b"CSSStyleDeclaration",
                    b"CSSRule",
                    b"CSSStyleRule",
                ] {
                    let ck_n = istr(tc, cname);
                    if top_global
                        .get(tc, ck_n.into())
                        .and_then(as_obj)
                        .and_then(|c| c.get(tc, istr(tc, b"prototype").into()))
                        .is_some_and(|p| p.strict_equals(hp.into()))
                    {
                        let _ = win.get(tc, ck_n.into());
                        if tc.has_caught() {
                            crate::webidl::core::v8_util::tc_reset_safe!(tc);
                        }
                        keep_ctor = iframe_fast_has_win_free_ctor_proto(tc, cp).unwrap_or(false);
                        break;
                    }
                }
            }
            let keep_ctor = keep_ctor && {
                let ok = cp
                    .get(tc, ck.into())
                    .and_then(as_obj)
                    .is_some_and(|co| priv_get(tc, co, PRIV_WIN_FREE_CTOR).is_some());
                if tc.has_caught() {
                    crate::webidl::core::v8_util::tc_reset_safe!(tc);
                    false
                } else {
                    ok
                }
            };
            if let Some(ref sc) = scrub_ctx {
                scrub_child_proto_iframe_props(
                    tc,
                    top_global,
                    sc,
                    cp,
                    host_proto_opt,
                    win,
                    child_ctx_opt,
                    old_doc_opt,
                    rid,
                );
            }
            if !keep_ctor {
                let _ = cp.delete(tc, ck.into());
                if tc.has_caught() {
                    crate::webidl::core::v8_util::tc_reset_safe!(tc);
                }
            }
        }
    }
    if let Some(packs) = priv_get_arr(scope, win, PRIV_CHILD_PROTO_PACKS) {
        for i in 0..packs.length() {
            if let Some(pack) = idx_arr(scope, packs, i) {
                for j in 0..4 {
                    let _ = pack.set_index(scope, j, nl);
                }
            }
        }
        let ppk = priv_key_bytes(scope, PRIV_CHILD_PROTO_PACKS);
        let _ = win.delete_private(scope, ppk);
    }
    if map_opt.is_some() {
        let pk = priv_key_bytes(scope, PRIV_CHILD_PROTO_MAP);
        let _ = win.delete_private(scope, pk);
    }
    if rid != 0 {
        iframe_fast_mark_realm_disposed(scope, rid);
        crate::dom_wrapper::mark_creation_realm_disposed(scope, rid);
    }
}

/// Demote an unloaded `_IframeDocument`'s orphan DOM subtree root so its
/// wrappers drop from strong `v8::Global` roots to weak handles and become
/// eligible for V8 GC + `DomTree::free_subtree`, and remove any per-iframe
/// `ext_sheets` metadata (`\0iframe_base:{nid}`, `\0adopted_iframe:{nid}`).
pub(crate) fn cleanup_unloaded_iframe_doc(
    scope: &mut v8::PinScope<'_, '_>,
    old_doc: Local<'_, v8::Object>,
) {
    let cur_g = scope.get_current_context().global(scope);
    let top_global =
        super::iframe_context::top_global_for_child_global(scope, cur_g).unwrap_or(cur_g);
    let nl: Local<v8::Value> = v8::null(scope).into();
    let old_root_opt = prop_obj(scope, old_doc, "_root");
    let win_opt = iframe_fast_doc_win(scope, old_doc)
        .or_else(|| prop_obj(scope, old_doc, "_win"))
        .or_else(|| old_root_opt.and_then(|r| priv_get_obj(scope, r, PRIV_IFRAME_ROOT_WIN)));
    let doc_rid = win_opt
        .map(|w| win_realm_id(scope, w))
        .filter(|&r| r != 0)
        .unwrap_or_else(|| doc_realm_id(scope, old_doc));
    iframe_fast_mark_doc_unloaded(scope, old_doc);
    for slot in [
        b"diting#g:focused" as &[u8],
        b"diting#g:tiFocused",
        b"diting#g:clickTarget",
        b"diting#g:spaceActiveEl",
        b"diting#g:nextSpvTarget",
    ] {
        if let Some(el) = priv_get_obj(scope, top_global, slot) {
            let matches_doc = prop_obj(scope, el, "_ownerDoc")
                .or_else(|| prop_obj(scope, el, "ownerDocument"))
                .is_some_and(|d| d.strict_equals(old_doc.into()));
            let matches_rid = doc_rid != 0
                && crate::dom_wrapper::dom_node_nid(scope, el)
                    .filter(|&n| n >= 0)
                    .is_some_and(|n| crate::dom_wrapper::node_creation_realm(scope, n) == doc_rid);
            if matches_doc || matches_rid {
                priv_set(scope, top_global, slot, nl);
            }
        }
    }
    if let Some(w) = win_opt
        && let Some(inc) = priv_get_obj(scope, top_global, b"diting#g:incumbentWindow")
    {
        let unwrapped = super::iframe_context::unwrap_iframe_win(scope, inc);
        let matches_proxy = super::iframe_nav::frame_el_of_win(scope, w)
            .and_then(|fe| {
                priv_get_obj(scope, fe, b"diting#iframeWinProxy")
                    .or_else(|| prop_obj(scope, fe, "_iframeWinProxy"))
            })
            .is_some_and(|p| p.strict_equals(inc.into()));
        if inc.strict_equals(w.into()) || unwrapped.strict_equals(w.into()) || matches_proxy {
            priv_set(scope, top_global, b"diting#g:incumbentWindow", nl);
        }
    }
    crate::webidl::dom::events_handlers::release_pointer_capture_for_doc(
        scope, top_global, old_doc,
    );
    let disposed_nodes = super::iframe_cleanup::cleanup_iframe_runtime(
        scope,
        top_global,
        win_opt,
        Some(old_doc),
        old_root_opt,
    );
    if disposed_nodes > 0 {
        super::iframe_context::note_disposed_iframe_dom_nodes(scope, disposed_nodes);
    }
    if let Some(inert_doc) = prop_obj(scope, old_doc, "_inertTemplateDoc")
        && let Some(inid) = crate::dom_wrapper::dom_node_nid(scope, inert_doc)
        && inid >= 0
    {
        crate::dom_wrapper::wrapper_demote_nids(scope, &[inid]);
    }
    let Some(old_root) = old_root_opt else {
        return;
    };
    crate::dom_wrapper::set_iframe_doc_root_flag(scope, old_root, false);
    let pk = priv_key_bytes(scope, PRIV_IFRAME_ROOT_WIN);
    let _ = old_root.delete_private(scope, pk);
    if let Some(rnid) = crate::dom_wrapper::dom_node_nid(scope, old_root)
        && rnid >= 0
    {
        let _ = crate::dom_direct::with_dom_tree_ref(scope, |dom| {
            dom.0
                .invalidate_iframe_subtree_caches(diting_dom::NodeId::new(rnid as u32));
        });
        crate::document::ext_sheet_put(scope, &format!("\u{0}iframe_base:{rnid}"), "");
        crate::document::ext_sheet_put(scope, &format!("\u{0}adopted_iframe:{rnid}"), "");
        let _ = crate::layout_host::with_layout_host_ref(scope, |h| {
            h.purge_iframe_layout_caches(rnid);
        });
        crate::dom_wrapper::prune_dead_doc_root_nids_and_drain(scope, rnid);
    }
}

/// Returns `true` if `url` is still referenced by an in-flight navigable load,
/// the replacing frame element itself (e.g. lazy-doc -> real-doc same-URL
/// transition or reload), or any other live registered iframe. Prevents
/// `cleanup_iframe_misc_retainers` from evicting `diting#g:iframeRespHeaders` /
/// `diting#g:pendingIframeCsp` before `_runSrcdocScripts` consumes them.
pub(super) fn is_iframe_url_still_active(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    win_opt: Option<Local<'_, v8::Object>>,
    url: &str,
) -> bool {
    if priv_get(scope, top_global, b"diting#g:inflightIframes")
        .and_then(|v| v.number_value(scope))
        .is_some_and(|n| n > 0.0)
    {
        return true;
    }
    let frame_uses_url = |scope: &mut v8::PinScope<'_, '_>, fe: Local<'_, v8::Object>| -> bool {
        if prop_str(scope, fe, "_iframeLoadUrl").as_deref() == Some(url) {
            return true;
        }
        prop_obj(scope, fe, "_iframeDoc").is_some_and(|fdoc| {
            old_doc_opt.is_none_or(|od| !fdoc.strict_equals(od.into()))
                && prop_str(scope, fdoc, "_url").as_deref() == Some(url)
        })
    };
    let own_fe = old_doc_opt
        .and_then(|d| {
            priv_get_obj(scope, d, b"diting#iframeEl").or_else(|| prop_obj(scope, d, "_iframeEl"))
        })
        .or_else(|| win_opt.and_then(|w| super::iframe_nav::frame_el_of_win(scope, w)));
    if let Some(fe) = own_fe {
        let live_frame = prop_bool(scope, fe, "isConnected")
            || (prop_obj(scope, fe, "parentNode").is_some()
                && prop_obj(scope, fe, "_ownerDoc")
                    .is_some_and(|od| !prop_bool(scope, od, "_unloaded")));
        if live_frame && frame_uses_url(scope, fe) {
            return true;
        }
    }
    if let Some(ir_st) = crate::webidl::dom::domcore_node::sr_slot_arr(scope, top_global)
        .and_then(|a| idx_arr(scope, a, 5))
        && let Some(fregs) = idx_set(scope, ir_st, 1)
        && fregs.size() > 0
    {
        let regs_arr = fregs.as_array(scope);
        for ri in 0..regs_arr.length() {
            let Some(reg) = idx_arr(scope, regs_arr, ri) else {
                continue;
            };
            for fi in 0..reg.length() {
                if let Some(fe) = idx_obj(scope, reg, fi)
                    && frame_uses_url(scope, fe)
                {
                    return true;
                }
            }
        }
    }
    false
}
