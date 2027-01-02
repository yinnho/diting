//! Fixed generic V8 `extern "C"` callbacks serving all WebIDL interfaces.
//!
//! Exactly 10 raw callbacks are registered in [`external_refs`]. Every
//! `FunctionTemplate` created by [`super::install`] carries a positive 29-bit
//! Smi in its `data` slot indexing `(segment, local_index)` into the static
//! [`super::registry`]. Adding any number of WebIDL interfaces or members
//! never appends a single entry to V8's `external_references` table.

use super::convert::{
    illegal_constructor, illegal_invocation, new_dom_exception, throw_type_error,
};
use super::desc::{
    CtorKind, IfaceDesc, MemberDesc, MemberHandler, MemberKey, SlotDefault, SlotDesc, SlotVal,
    StubReturn,
};
use super::registry::{SegmentReg, resolve_iface, resolve_member};
use super::v8_util::{as_fn, as_obj, istr, webidl_cb};
use v8::{FunctionCallbackInfo, Local, ReturnValue};

type RawCb = unsafe extern "C" fn(*const FunctionCallbackInfo);

/// Fixed external references for the entire WebIDL binding kernel.
/// Append-only contract: never reorder or remove entries once snapshotted.
macro_rules! extend_mod_refs {
    ($refs:ident; $($d:ident :: $m:ident),* $(,)?) => {
        $($refs.extend_from_slice(crate::webidl::$d::$m::EXTERNAL_REFS);)*
    };
}

pub fn external_refs() -> Vec<v8::ExternalReference> {
    let mut refs: Vec<RawCb> = vec![
        cb_ctor as RawCb,
        cb_illegal_ctor as RawCb,
        cb_getter as RawCb,
        cb_setter as RawCb,
        cb_method as RawCb,
        cb_static_get as RawCb,
        cb_static_set as RawCb,
        cb_static_method as RawCb,
        cb_stub_sync as RawCb,
        cb_stub_promise as RawCb,
        crate::webidl::finalize::finalize_core::cb_reorder_window as RawCb,
    ];
    refs.extend_from_slice(super::v8_util::EXTERNAL_REFS);
    refs.extend(crate::webidl::finalize::finalize_window::window_external_refs());
    extend_mod_refs!(refs;
        finalize::finalize_ladders, finalize::finalize_patches, finalize::finalize_surface, finalize::finalize_sweeps, html::reflect,
        dom::event_subclasses, core::value_families, media::media_rtc_values, canvas::canvas_api, perf::notification_api,
        perf::sensor_api, html::editctx_api, storage::storage_api, cssom::fontface_api,
    );
    refs.extend_from_slice(crate::webidl::cssom::fontface_api::EXTRA_REFS);
    extend_mod_refs!(refs;
        cssom::fontface_load, dom::treewalker_api, media::speech_api, dom::intersection_api, dom::dom_patches_api,
        dom::collections_api, dom::docmisc_api, dom::attributes_api, dom::xpath_api, dom::uievent_api, fetch::headers_api,
        fetch::fetchbody, fetch::request_api, fetch::fetchapi_api, anim::anim_effect, anim::anim_state, anim::anim_api, cssom::stylemap_api,
        html::htmlelement_api, dom::domsmall_api, media::htmlmedia_api, core::prelude_bridge, html::htmlreflect_api,
        html::htmlreflect_impl, core::runtime_shims, core::webapi_takeovers, window::tail_dom_canvas, window::tail_canvas_range,
        window::tail_media_css, window::tail_transports, window::tail_chrome157, window::tail_xr_events, window::tail_xslt_pseudo,
        dom::dom_shims_core, core::webapi_shims, dom::dom_shims_events, window::window_shims, core::async_shims,
        cssom::css_dom, perf::dom_ua, fetch::blob_form, html::transfer_usp, html::datatransfer_fs,
        window::window_console, fetch::abort_sse, cssom::css_rects, media::elem_media, media::media_load, perf::url_doc,
        dom::dom_tokens_life, dom::events_handlers, window::console_img, dom::dom_wrap_sel,
        cssom::css_decl, cssom::cssom_sheets, perf::plugins, perf::screen_cdp, worker::clone_worker,
        security::sanitizer, window::extras_api, html::forms_act, perf::history_mo, dom::inner_text,
        security::fingerprint_init, dom::domhit_prep, dom::event_hooks, perf::nav_core, perf::nav_api,
        core::world_membrane, fetch::fetch_helpers, crypto::ed25519, canvas::videoframe, canvas::path2d,
        dom::domparser, streams::text_codec, dom::document_gaps, dom::event_classes, streams::streams_core,
        streams::streams_byob, streams::streams_reader, streams::streams_qs, streams::message_port,
        html::form_validation, streams::websocket, cssom::media_queries, dom::named_access, html::html_table,
        html::html_insert, iframe::iframe_registry, html::script_prep, fetch::fetch_impl, cssom::font_presence,
        core::bchk_apis, dom::serializer, cssom::typedom_math, canvas::canvas_font, perf::intl_date,
        perf::navigator_persona, cssom::css_rules, cssom::css_rules_keyframes, worker::worker_core,
        worker::service_worker, worker::service_worker_boot, worker::service_worker_fetch, dom::custom_elements, canvas::webgl_ext,
        canvas::webgl, dom::range, dom::selection, media::media_source, iframe::iframe_doc, iframe::iframe_nav_api,
        iframe::iframe_nav, iframe::iframe_win, iframe::iframe_write, html::html_controls, html::html_controls_sel,
        media::audio_nodes, media::audio_ctx, media::audio_speech, perf::timer_belt,
        anim::anim_lifecycle, anim::anim_transition, perf::perf_entries, perf::perf_observer,
        perf::perf_api, perf::perf_popup, fetch::xhr, fetch::xhr_gate, media::webrtc_media, storage::opfs,
        media::webrtc_pc, media::webrtc_sats, window::webgaps_core, window::webgaps_rtc,
        window::webgaps_css_cookie, canvas::canvas2d_text, canvas::canvas2d_draw, canvas::canvas2d_elem,
        storage::idb_keys, storage::idb_range, storage::idb_tx, storage::idb_cursor, storage::idb_store,
        storage::idb_db_index, storage::idb_factory, crypto::crypto_keys, crypto::crypto_asym,
        crypto::crypto_cipher_kdf, crypto::crypto_sign_gen, crypto::crypto_subtle, cssom::computed_style,
        svg::svg_values, svg::svg_geom, svg::svg_point_list, svg::svg_lists, svg::svg_animated,
        svg::svg_elements, html::htmlelem_core, html::htmlelem_form_iframe,
    );
    refs.extend_from_slice(crate::webidl::html::htmlelem_form_iframe::EXTRA_REFS);
    extend_mod_refs!(refs;
        html::htmlelem_svg_canvas, html::html_dialog, html::htmlelem_media_img, core::bootstrap,
        dom::domcore_node,
    );
    refs.extend_from_slice(crate::webidl::dom::domcore_node::POS_EXTERNAL_REFS);
    extend_mod_refs!(refs;
        dom::domcore_chardata, dom::domcore_elem, dom::domcore_elem_query, dom::domcore_elem_ext,
        dom::domcore_elem_box, dom::domcore_doc, dom::domcore_doc_ops, dom::domcore_sub,
    );
    refs.extend_from_slice(crate::webidl::dom::domcore_sub::EXTRA_EXTERNAL_REFS);
    extend_mod_refs!(refs;
        perf::idle_detector, dom::webmcp_api, dom::live_collections, cssom::geometry_utils, security::csp_report,
    );
    refs.extend_from_slice(crate::webidl::security::csp_report::EXTRA_REFS);
    extend_mod_refs!(refs;
        security::trusted_types_sinks, perf::perf_rt, cssom::css_state, dom::domcore_move_before,
        dom::collections_static_nl, dom::range_mut, html::html_controls_label,
    );
    refs.extend_from_slice(crate::webidl::html::forms_act::RESET_EXTERNAL_REFS);
    extend_mod_refs!(refs; anim::anim_interp, worker::worklet, perf::js_nav, streams::ws_stream);
    refs.extend(crate::dom_wrapper::dom_wrapper_external_refs());
    let mut out: Vec<v8::ExternalReference> = refs
        .into_iter()
        .map(|f| v8::ExternalReference { function: f })
        .collect();
    out.extend(crate::webidl::finalize::html_all::html_all_external_refs());
    out
}

#[inline]
fn platform_proxy_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(
        scope,
        b"diting:platform_proxy",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    v8::Private::for_api(scope, Some(k))
}

/// Construct a Diting-owned platform `v8::Proxy` whose handler carries an
/// unforgeable private marker. Only proxies created here share their target's
/// WebIDL brand/prototype identity; author `new Proxy(obj, handler)` and
/// revoked proxies are rejected without invoking any JS traps.
#[inline]
pub(crate) fn new_platform_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'s, v8::Object>,
    handler: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Proxy>> {
    if !handler.is_proxy() {
        let key = platform_proxy_priv_key(scope);
        if handler.has_private(scope, key) != Some(true) {
            let tv = v8::Boolean::new(scope, true);
            let _ = handler.set_private(scope, key, tv.into());
        }
    }
    v8::Proxy::new(scope, target, handler)
}

/// Mark a reusable internal Proxy handler object as platform-owned before
/// wrapping targets via `v8::Proxy::new` / `new_platform_proxy`.
#[inline]
pub(crate) fn mark_platform_proxy_handler(
    scope: &mut v8::PinScope<'_, '_>,
    handler: Local<'_, v8::Object>,
) {
    if !handler.is_proxy() {
        let key = platform_proxy_priv_key(scope);
        if handler.has_private(scope, key) != Some(true) {
            let tv = v8::Boolean::new(scope, true);
            let _ = handler.set_private(scope, key, tv.into());
        }
    }
}

/// Mark a reusable CDP isolated-world membrane Proxy handler whose per-element
/// native backing object lives in the proxy target's private slot
/// ([`mark_membrane_proxy_target_backing`]). Sharing one stateless handler per
/// isolated world avoids allocating 7 trap closures per wrapped DOM element.
#[inline]
pub(crate) fn mark_membrane_proxy_handler_shared(
    scope: &mut v8::PinScope<'_, '_>,
    handler: Local<'_, v8::Object>,
) {
    if !handler.is_proxy() {
        let key = platform_proxy_priv_key(scope);
        let tag = v8::Integer::new(scope, 2);
        let _ = handler.set_private(scope, key, tag.into());
    }
}

/// Attach the native WebIDL backing object to the `target` of a membrane Proxy
/// using a shared stateless handler marked with [`mark_membrane_proxy_handler_shared`].
#[inline]
pub(crate) fn mark_membrane_proxy_target_backing(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    backing: Local<'_, v8::Object>,
) {
    if !target.is_proxy() {
        let key = platform_proxy_priv_key(scope);
        let _ = target.set_private(scope, key, backing.into());
    }
}

/// Construct a membrane `v8::Proxy` whose shared handler was marked with
/// [`mark_membrane_proxy_handler_shared`] and whose per-element native backing
/// is stored on `target`.
#[inline]
pub(crate) fn new_shared_membrane_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'s, v8::Object>,
    handler: Local<'s, v8::Object>,
    backing: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Proxy>> {
    mark_membrane_proxy_target_backing(scope, target, backing);
    v8::Proxy::new(scope, target, handler)
}

/// Mark a CDP isolated-world membrane Proxy handler whose JS target is an
/// isolated expando bag rather than the underlying native WebIDL object.
/// [`unwrap_platform_proxy`] resolves this handler directly to `backing`
/// without exposing `backing` to JS or invoking any Proxy traps.
#[inline]
pub(crate) fn mark_membrane_proxy_handler(
    scope: &mut v8::PinScope<'_, '_>,
    handler: Local<'_, v8::Object>,
    backing: Local<'_, v8::Object>,
) {
    if !handler.is_proxy() {
        let key = platform_proxy_priv_key(scope);
        let _ = handler.set_private(scope, key, backing.into());
    }
}

#[inline]
fn membrane_world_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_utf8(
        scope,
        b"diting#membraneWorld",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    v8::Private::for_api(scope, Some(k))
}

/// Attach `[ms, w]` world-membrane metadata to a membrane proxy's `handler` so
/// native prototype methods called via `Document.prototype.querySelector.call(isoDoc, ...)`
/// can wrap their returned DOM values back into the receiver's isolated world.
#[inline]
pub fn mark_membrane_world(
    scope: &mut v8::PinScope<'_, '_>,
    handler: Local<'_, v8::Object>,
    world_pair: Local<'_, v8::Value>,
) {
    if !handler.is_proxy() {
        let key = membrane_world_priv_key(scope);
        let _ = handler.set_private(scope, key, world_pair);
    }
}

/// If `obj` is a membrane proxy with recorded world metadata, return `[ms, w]`.
#[inline]
pub fn membrane_world_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    if !obj.is_proxy() {
        return None;
    }
    let proxy = Local::<v8::Proxy>::try_from(obj).ok()?;
    if proxy.is_revoked() {
        return None;
    }
    let handler = as_obj(proxy.get_handler(scope))?;
    if handler.is_proxy() {
        return None;
    }
    let key = membrane_world_priv_key(scope);
    handler
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

/// Mark a non-Proxy isolated-world membrane wrapper object (such as `File`,
/// `Blob`, `FormData`, `AbortSignal`, `Navigation`, `NavigationHistoryEntry`)
/// with its native backing object so `unwrap_platform_proxy` unwraps it in O(1).
#[inline]
pub fn mark_membrane_object_backing(
    scope: &mut v8::PinScope<'_, '_>,
    wrapper: Local<'_, v8::Object>,
    backing: Local<'_, v8::Object>,
) {
    if !wrapper.is_proxy() {
        crate::dom_wrapper::mark_membrane_objects_present(scope);
        let key = platform_proxy_priv_key(scope);
        let _ = wrapper.set_private(scope, key, backing.into());
    }
}

/// Resolve a JS object to its native WebIDL backing object:
/// - Ordinary (non-Proxy) objects unwrap any `mark_membrane_object_backing`
///   slot and otherwise return `Some(obj)`.
/// - Diting-owned platform Proxies unwrap to their underlying target without
///   invoking JS traps.
/// - Diting-owned isolated-world membrane Proxies unwrap to their private
///   backing object (and continue unwrapping if that backing object is itself
///   a platform Proxy such as `<form>` or `<select>`).
/// - Author `new Proxy(...)` and revoked Proxies return `None` without
///   invoking any `getPrototypeOf` / `get` traps.
#[inline]
pub fn unwrap_platform_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let mut obj = Local::new(scope, obj);
    let mut hops = 0u8;
    loop {
        if hops >= 4 {
            return None;
        }
        if obj.is_proxy() {
            hops += 1;
            let proxy = Local::<v8::Proxy>::try_from(obj).ok()?;
            if proxy.is_revoked() {
                return None;
            }
            let handler = as_obj(proxy.get_handler(scope))?;
            if handler.is_proxy() {
                return None;
            }
            let key = platform_proxy_priv_key(scope);
            let priv_val = handler.get_private(scope, key)?;
            if priv_val.is_boolean() && priv_val.boolean_value(scope) {
                obj = as_obj(proxy.get_target(scope))?;
            } else if priv_val.is_int32() {
                let target = as_obj(proxy.get_target(scope))?;
                obj = target.get_private(scope, key).and_then(as_obj)?;
            } else {
                obj = as_obj(priv_val)?;
            }
            continue;
        }
        if !crate::dom_wrapper::has_membrane_objects(scope) {
            return Some(obj);
        }
        let key = platform_proxy_priv_key(scope);
        if let Some(backing) = obj.get_private(scope, key).and_then(as_obj)
            && !backing.strict_equals(obj.into())
        {
            hops += 1;
            obj = backing;
            continue;
        }
        return Some(obj);
    }
}

/// Unwrap ONLY isolated-world membrane wrappers (Proxy or non-Proxy), stopping
/// at native platform Proxies such as `HTMLFormElement` or `HTMLSelectElement`
/// so wrapper identity (`form === button.form`) is never broken when passing
/// nodes into DOM mutation APIs or wrapper tables.
#[inline]
pub fn unwrap_membrane_only<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let mut obj = Local::new(scope, obj);
    let mut hops = 0u8;
    loop {
        if hops >= 4 {
            return None;
        }
        if obj.is_proxy() {
            let proxy = Local::<v8::Proxy>::try_from(obj).ok()?;
            if proxy.is_revoked() {
                return None;
            }
            let handler = as_obj(proxy.get_handler(scope))?;
            if handler.is_proxy() {
                return None;
            }
            let key = platform_proxy_priv_key(scope);
            let priv_val = handler.get_private(scope, key)?;
            if priv_val.is_boolean() && priv_val.boolean_value(scope) {
                // Native platform Proxy (e.g. HTMLFormElement / HTMLSelectElement):
                // preserve its public Proxy identity!
                return Some(obj);
            }
            hops += 1;
            if priv_val.is_int32() {
                let target = as_obj(proxy.get_target(scope))?;
                obj = target.get_private(scope, key).and_then(as_obj)?;
            } else {
                obj = as_obj(priv_val)?;
            }
            continue;
        }
        if !crate::dom_wrapper::has_membrane_objects(scope) {
            return Some(obj);
        }
        let key = platform_proxy_priv_key(scope);
        if let Some(backing) = obj.get_private(scope, key).and_then(as_obj)
            && !backing.strict_equals(obj.into())
        {
            hops += 1;
            obj = backing;
            continue;
        }
        return Some(obj);
    }
}

#[inline]
fn is_brand_unwrapped(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
    brand_id: u16,
    subtree_end: u16,
) -> bool {
    if obj.internal_field_count() < 1 {
        return false;
    }
    // Native DOM wrappers store `nid` in InternalField(0) and `DOM_BRAND_MAGIC`
    // in InternalField(1); never mistake a DOM `nid` for a WebIDL Euler brand ID.
    if crate::dom_wrapper::is_dom_wrapper_unwrapped(scope, obj) {
        return false;
    }
    let Some(raw) = obj.get_internal_field(scope, 0) else {
        return false;
    };
    let Ok(val): Result<Local<v8::Value>, _> = raw.try_into() else {
        return false;
    };
    let Some(b) = val.int32_value(scope) else {
        return false;
    };
    b >= i32::from(brand_id) && b <= i32::from(subtree_end)
}

/// O(1) unforgeable Euler-interval brand check against V8 internal field 0.
#[inline]
pub fn is_brand(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
    brand_id: u16,
    subtree_end: u16,
) -> bool {
    let Some(obj) = unwrap_platform_proxy(scope, obj) else {
        return false;
    };
    is_brand_unwrapped(scope, obj, brand_id, subtree_end)
}

#[inline]
pub fn is_iface_instance(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
    iface: &IfaceDesc,
) -> bool {
    let Some(obj) = unwrap_platform_proxy(scope, obj) else {
        return false;
    };
    if is_brand_unwrapped(scope, obj, iface.brand_id, iface.subtree_end) {
        return true;
    }
    // Transitional Phase B fallback: for legacy JS-constructed classes AND native
    // DOM wrappers patched via `patch_missing_segment`, enforce the exact
    // prototype-chain check (`obj !== P && P.isPrototypeOf(obj)`).
    if iface
        .flags
        .contains(super::desc::IfaceFlags::PATCH_MISSING_ONLY)
        && (obj.internal_field_count() == 0
            || crate::dom_wrapper::is_dom_wrapper_unwrapped(scope, obj))
    {
        let global = scope.get_current_context().global(scope);
        let k = v8::String::new(scope, iface.name).unwrap();
        let pk = istr(scope, b"prototype");
        let Some(proto) = global
            .get(scope, k.into())
            .and_then(as_obj)
            .and_then(|c| c.get(scope, pk.into()))
            .and_then(as_obj)
        else {
            return false;
        };
        let mut cur = obj.get_prototype(scope);
        while let Some(p) = cur {
            if crate::webidl::iframe::iframe_proto::proto_matches(scope, p, proto.into()) {
                return true;
            }
            let Some(po) = as_obj(p) else {
                break;
            };
            cur = po.get_prototype(scope);
        }
    }
    false
}

/// Write `(brand_id, handle)` into internal fields 0 and 1.
#[inline]
pub fn write_handle(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
    brand_id: u16,
    handle: u32,
) {
    let b = v8::Integer::new(scope, i32::from(brand_id));
    let h = v8::Integer::new_from_unsigned(scope, handle);
    obj.set_internal_field(0, b.into());
    obj.set_internal_field(1, h.into());
}

/// Brand-checked read of the `u32` handle stored in internal field 1.
#[inline]
pub fn read_handle(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
    brand_id: u16,
    subtree_end: u16,
) -> Option<u32> {
    let obj = unwrap_platform_proxy(scope, obj)?;
    if obj.internal_field_count() < 2 || !is_brand_unwrapped(scope, obj, brand_id, subtree_end) {
        return None;
    }
    let raw = obj.get_internal_field(scope, 1)?;
    let val: Local<v8::Value> = raw.try_into().ok()?;
    val.uint32_value(scope)
}

fn root_of(reg: SegmentReg, mut iface_idx: usize) -> Option<IfaceDesc> {
    let mut cur = reg.iface_at(iface_idx)?;
    while let Some(p) = cur.parent {
        iface_idx = p as usize;
        cur = reg.iface_at(iface_idx)?;
    }
    Some(cur)
}

fn value_slots_of(iface: &IfaceDesc) -> Option<&'static [SlotDesc]> {
    match iface.ctor {
        CtorKind::ValueSlots { slots, .. } => Some(slots),
        _ => None,
    }
}

fn conv_slot(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    def: SlotDefault,
    use_default: bool,
    prefix: &str,
) -> Option<SlotVal> {
    if v.is_undefined() && use_default {
        return Some(match def {
            SlotDefault::Num(n) => SlotVal::Num(n),
            SlotDefault::Str(s) => SlotVal::Str(s.to_string()),
        });
    }
    match def {
        SlotDefault::Num(_) => {
            if v.is_symbol() {
                throw_type_error(
                    scope,
                    &format!("{prefix}: Cannot convert a Symbol value to a number"),
                );
                return None;
            }
            v.number_value(scope).map(SlotVal::Num)
        }
        SlotDefault::Str(_) => {
            if v.is_symbol() {
                throw_type_error(
                    scope,
                    &format!("{prefix}: Cannot convert a Symbol value to a string"),
                );
                return None;
            }
            let s = v.to_string(scope)?;
            Some(SlotVal::Str(s.to_rust_string_lossy(scope)))
        }
    }
}

fn slot_to_js<'s>(scope: &mut v8::PinScope<'s, '_>, v: &SlotVal) -> Local<'s, v8::Value> {
    match v {
        SlotVal::Num(n) => v8::Number::new(scope, *n).into(),
        SlotVal::Str(s) => v8::String::new(scope, s).unwrap().into(),
    }
}

fn write_slots(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
    brand_id: u16,
    vals: &[SlotVal],
) {
    let b = v8::Integer::new(scope, i32::from(brand_id));
    obj.set_internal_field(0, b.into());
    for (i, val) in vals.iter().enumerate() {
        let js = slot_to_js(scope, val);
        obj.set_internal_field(i + 1, js.into());
    }
}

fn read_slots(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
    iface: &IfaceDesc,
    slots: &[SlotDesc],
) -> Option<Vec<SlotVal>> {
    let obj = unwrap_platform_proxy(scope, obj)?;
    if !is_iface_instance(scope, obj, iface) {
        return None;
    }
    if obj.internal_field_count() < 1 + slots.len() {
        return None;
    }
    let mut out = Vec::with_capacity(slots.len());
    for (i, s) in slots.iter().enumerate() {
        let f: Local<v8::Value> = obj.get_internal_field(scope, i + 1)?.try_into().ok()?;
        out.push(match s.default {
            SlotDefault::Num(_) => SlotVal::Num(f.number_value(scope)?),
            SlotDefault::Str(_) => SlotVal::Str(f.to_string(scope)?.to_rust_string_lossy(scope)),
        });
    }
    Some(out)
}

fn member_name_str(member: &MemberDesc) -> &'static str {
    match member.key {
        MemberKey::Str(s) => s,
        MemberKey::Symbol(_) => "[Symbol]",
    }
}

fn stub_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ret: StubReturn,
    iface_name: &str,
    member_name: &str,
) -> Option<Local<'s, v8::Value>> {
    match ret {
        StubReturn::Undefined => Some(v8::undefined(scope).into()),
        StubReturn::Null => Some(v8::null(scope).into()),
        StubReturn::False => Some(v8::Boolean::new(scope, false).into()),
        StubReturn::True => Some(v8::Boolean::new(scope, true).into()),
        StubReturn::Zero => Some(v8::Integer::new(scope, 0).into()),
        StubReturn::EmptyStr => Some(istr(scope, b"").into()),
        StubReturn::Str(s) => Some(v8::String::new(scope, s).unwrap().into()),
        StubReturn::EmptyArray => Some(v8::Array::new(scope, 0).into()),
        StubReturn::EmptyObject => Some(v8::Object::new(scope).into()),
        StubReturn::SupportedFalse => {
            let o = v8::Object::new(scope);
            let k = istr(scope, b"supported");
            let v = v8::Boolean::new(scope, false);
            o.set(scope, k.into(), v.into());
            Some(o.into())
        }
        StubReturn::NotSupportedError => {
            let exc = new_dom_exception(
                scope,
                &format!("Failed to execute '{member_name}' on '{iface_name}': Not supported."),
                "NotSupportedError",
            );
            scope.throw_exception(exc);
            None
        }
        StubReturn::NotAllowedError => {
            let exc = new_dom_exception(
                scope,
                &format!("Failed to execute '{member_name}' on '{iface_name}': Permission denied."),
                "NotAllowedError",
            );
            scope.throw_exception(exc);
            None
        }
    }
}

fn emit_stub_promise(
    scope: &mut v8::PinScope<'_, '_>,
    ret: StubReturn,
    iface_name: &str,
    member_name: &str,
    rv: &mut ReturnValue<'_, v8::Value>,
) {
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let promise = resolver.get_promise(scope);
    match ret {
        StubReturn::NotSupportedError => {
            let exc = new_dom_exception(
                scope,
                &format!("Failed to execute '{member_name}' on '{iface_name}': Not supported."),
                "NotSupportedError",
            );
            resolver.reject(scope, exc);
        }
        StubReturn::NotAllowedError => {
            let exc = new_dom_exception(
                scope,
                &format!("Failed to execute '{member_name}' on '{iface_name}': Permission denied."),
                "NotAllowedError",
            );
            resolver.reject(scope, exc);
        }
        other => {
            if let Some(val) = stub_value(scope, other, iface_name, member_name) {
                resolver.resolve(scope, val);
            }
        }
    }
    rv.set(promise.into());
}

// ---- The 10 fixed raw V8 callbacks ----

webidl_cb!(pub(crate) fn cb_ctor(scope, args, mut rv) {
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((reg, iface, idx)) = resolve_iface(raw) else {
        illegal_constructor(scope);
        return;
    };
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct '{}': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
                iface.name
            ),
        );
        return;
    }
    match iface.ctor {
        CtorKind::Illegal => illegal_constructor(scope),
        CtorKind::ValueSlots { slots, .. } => {
            let prefix = format!("Failed to construct '{}'", iface.name);
            let mut vals = Vec::with_capacity(slots.len());
            for (i, s) in slots.iter().enumerate() {
                match conv_slot(scope, args.get(i as i32), s.default, true, &prefix) {
                    Some(v) => vals.push(v),
                    None => return,
                }
            }
            write_slots(scope, args.this(), iface.brand_id, &vals);
        }
        CtorKind::Custom { func, .. } => {
            if let Some(ni) = reg.native_iface_at(idx as usize) {
                func(scope, &args, ni, &mut rv);
            } else {
                illegal_constructor(scope);
            }
        }
    }
});

webidl_cb!(pub(crate) fn cb_illegal_ctor(scope) {
    illegal_constructor(scope);
});

webidl_cb!(pub(crate) fn cb_getter(scope, args, mut rv) {
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((reg, iface, member, midx)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    match member.handler {
        MemberHandler::NativeGet(get_fn) | MemberHandler::NativeGetSet(get_fn, _) => {
            if !is_iface_instance(scope, this, &iface) {
                illegal_invocation(scope);
                return;
            }
            if let (Some(ni), Some(nm)) = (
                reg.native_iface_at(member.iface_id as usize),
                reg.native_member_at(midx as usize),
            ) {
                get_fn(scope, this, ni, nm, &mut rv);
            }
        }
        MemberHandler::ValueSlot { slot_idx, .. } => {
            let Some(root) = root_of(reg, member.iface_id as usize) else {
                illegal_invocation(scope);
                return;
            };
            let Some(slots) = value_slots_of(&root) else {
                illegal_invocation(scope);
                return;
            };
            let Some(vals) = read_slots(scope, this, &iface, slots) else {
                illegal_invocation(scope);
                return;
            };
            let js = slot_to_js(scope, &vals[slot_idx as usize]);
            rv.set(js);
        }
        MemberHandler::DerivedSlot(f) => {
            let Some(root) = root_of(reg, member.iface_id as usize) else {
                illegal_invocation(scope);
                return;
            };
            let Some(slots) = value_slots_of(&root) else {
                illegal_invocation(scope);
                return;
            };
            let Some(vals) = read_slots(scope, this, &iface, slots) else {
                illegal_invocation(scope);
                return;
            };
            let js = slot_to_js(scope, &f(&vals));
            rv.set(js);
        }
        MemberHandler::StubGetter(ret) | MemberHandler::StubGetSet(ret) => {
            if !is_iface_instance(scope, this, &iface) {
                illegal_invocation(scope);
                return;
            }
            if let Some(v) = stub_value(scope, ret, iface.name, member_name_str(&member)) {
                rv.set(v);
            }
        }
        _ => illegal_invocation(scope),
    }
});

webidl_cb!(pub(crate) fn cb_setter(scope, args) {
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((reg, iface, member, midx)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    match member.handler {
        MemberHandler::NativeGetSet(_, set_fn) => {
            if !is_iface_instance(scope, this, &iface) {
                illegal_invocation(scope);
                return;
            }
            if let (Some(ni), Some(nm)) = (
                reg.native_iface_at(member.iface_id as usize),
                reg.native_member_at(midx as usize),
            ) {
                set_fn(scope, this, args.get(0), ni, nm);
            }
        }
        MemberHandler::ValueSlot {
            slot_idx,
            writable: true,
        } => {
            let Some(root) = root_of(reg, member.iface_id as usize) else {
                illegal_invocation(scope);
                return;
            };
            let Some(slots) = value_slots_of(&root) else {
                illegal_invocation(scope);
                return;
            };
            let Some(target) = unwrap_platform_proxy(scope, this) else {
                illegal_invocation(scope);
                return;
            };
            let Some(mut vals) = read_slots(scope, target, &iface, slots) else {
                illegal_invocation(scope);
                return;
            };
            let prefix = format!(
                "Failed to set the '{}' property on '{}'",
                member_name_str(&member),
                iface.name
            );
            let Some(n) = conv_slot(
                scope,
                args.get(0),
                slots[slot_idx as usize].default,
                false,
                &prefix,
            ) else {
                return;
            };
            vals[slot_idx as usize] = n;
            // Preserve the receiver's exact own brand_id (e.g. DOMRect stays DOMRect).
            let current_brand = target
                .get_internal_field(scope, 0)
                .and_then(|f| Local::<v8::Value>::try_from(f).ok())
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(i32::from(iface.brand_id)) as u16;
            write_slots(scope, target, current_brand, &vals);
        }
        MemberHandler::StubGetSet(_) => {
            if !is_iface_instance(scope, this, &iface) {
                illegal_invocation(scope);
            }
        }
        _ => illegal_invocation(scope),
    }
});

webidl_cb!(pub(crate) fn cb_method(scope, args, mut rv) {
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((reg, iface, member, midx)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    match member.handler {
        MemberHandler::NativeMethod(method_fn) => {
            if !is_iface_instance(scope, this, &iface) {
                illegal_invocation(scope);
                return;
            }
            if let (Some(ni), Some(nm)) = (
                reg.native_iface_at(member.iface_id as usize),
                reg.native_member_at(midx as usize),
            ) {
                method_fn(scope, &args, ni, nm, &mut rv);
            }
        }
        MemberHandler::ToJson => {
            let Some(root) = root_of(reg, member.iface_id as usize) else {
                illegal_invocation(scope);
                return;
            };
            let Some(slots) = value_slots_of(&root) else {
                illegal_invocation(scope);
                return;
            };
            let Some(vals) = read_slots(scope, this, &root, slots) else {
                illegal_invocation(scope);
                return;
            };
            let obj = v8::Object::new(scope);
            let (start, len) = root.proto_members;
            for offset in 0..len {
                let Some(m) = reg.member_at((start + offset) as usize) else {
                    continue;
                };
                let MemberKey::Str(name) = m.key else {
                    continue;
                };
                let v = match m.handler {
                    MemberHandler::ValueSlot { slot_idx, .. } => vals[slot_idx as usize].clone(),
                    MemberHandler::DerivedSlot(f) => f(&vals),
                    _ => continue,
                };
                let k = v8::String::new(scope, name).unwrap();
                let js = slot_to_js(scope, &v);
                obj.set(scope, k.into(), js);
            }
            rv.set(obj.into());
        }
        _ => illegal_invocation(scope),
    }
});

webidl_cb!(pub(crate) fn cb_static_get(scope, args, mut rv) {
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((reg, iface, member, midx)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return;
    };
    match member.handler {
        MemberHandler::StaticGet(get_fn) | MemberHandler::StaticGetSet(get_fn, _) => {
            if let (Some(ni), Some(nm)) = (
                reg.native_iface_at(member.iface_id as usize),
                reg.native_member_at(midx as usize),
            ) {
                get_fn(scope, args.this(), ni, nm, &mut rv);
            }
        }
        MemberHandler::StaticStubGetter(ret) => {
            if let Some(v) = stub_value(scope, ret, iface.name, member_name_str(&member)) {
                rv.set(v);
            }
        }
        _ => illegal_invocation(scope),
    }
});

webidl_cb!(pub(crate) fn cb_static_set(scope, args) {
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((reg, _iface, member, midx)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return;
    };
    if let MemberHandler::StaticGetSet(_, set_fn) = member.handler
        && let (Some(ni), Some(nm)) = (
            reg.native_iface_at(member.iface_id as usize),
            reg.native_member_at(midx as usize),
        )
    {
        set_fn(scope, args.this(), args.get(0), ni, nm);
    }
});

webidl_cb!(pub(crate) fn cb_static_method(scope, args, mut rv) -> Option<()> {
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((reg, iface, member, midx)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return None;
    };
    match member.handler {
        MemberHandler::StaticMethod(method_fn) => {
            if let (Some(ni), Some(nm)) = (
                reg.native_iface_at(member.iface_id as usize),
                reg.native_member_at(midx as usize),
            ) {
                method_fn(scope, &args, ni, nm, &mut rv);
            }
        }
        MemberHandler::StaticFactory {
            dict_name,
            dict_slots,
        } => {
            let fname = member_name_str(&member);
            let prefix = format!("Failed to execute '{fname}' on '{}'", iface.name);
            let mut vals: Vec<SlotVal> = dict_slots
                .iter()
                .map(|s| match s.default {
                    SlotDefault::Num(n) => SlotVal::Num(n),
                    SlotDefault::Str(t) => SlotVal::Str(t.to_string()),
                })
                .collect();
            let dict = args.get(0);
            if dict.is_undefined() || dict.is_null() {
                // empty dictionary -> defaults
            } else if let Some(d) = as_obj(dict) {
                // WebIDL: dictionary members are read in lexicographic order.
                let mut order: Vec<usize> = (0..dict_slots.len()).collect();
                order.sort_by_key(|&i| dict_slots[i].name);
                for i in order {
                    let k = v8::String::new(scope, dict_slots[i].name).unwrap();
                    let got = d.get(scope, k.into())?;
                    let n = conv_slot(scope, got, dict_slots[i].default, true, &prefix)?;
                    vals[i] = n;
                }
            } else {
                throw_type_error(
                    scope,
                    &format!("{prefix}: The provided value is not of type '{dict_name}'."),
                );
                return None;
            }
            let global = scope.get_current_context().global(scope);
            let k = v8::String::new(scope, iface.name).unwrap();
            let c = global.get(scope, k.into())?;
            let c = as_fn(c)?;
            let argv: Vec<Local<v8::Value>> = vals.iter().map(|n| slot_to_js(scope, n)).collect();
            if let Some(o) = c.new_instance(scope, &argv) {
                rv.set(o.into());
            }
        }
        MemberHandler::StaticStubSync(ret) => {
            if let Some(v) = stub_value(scope, ret, iface.name, member_name_str(&member)) {
                rv.set(v);
            }
        }
        MemberHandler::StaticStubPromise(ret) => {
            emit_stub_promise(scope, ret, iface.name, member_name_str(&member), &mut rv);
        }
        _ => illegal_invocation(scope),
    }
});

/// Chrome 157 `METHOD_LADDERS` `(min_args, is_promise)` specs for table-driven
/// `StubSync` / `StubPromise` methods installed by `patch_missing_segment`.
pub(crate) fn stub_ladder_spec(iface: &str, method: &str) -> Option<(i32, bool)> {
    match (iface, method) {
        ("BarcodeDetector", "detect") | ("CaptureController", "forwardWheel") => Some((1, true)),
        ("CaptureController", "setFocusBehavior")
        | ("Origin", "isSameOrigin")
        | ("Origin", "isSameSite")
        | ("TaskController", "setPriority")
        | ("TrustedTypePolicyFactory", "isHTML")
        | ("TrustedTypePolicyFactory", "isScript")
        | ("TrustedTypePolicyFactory", "isScriptURL") => Some((1, false)),
        ("TrustedTypePolicyFactory", "getAttributeType")
        | ("TrustedTypePolicyFactory", "getPropertyType") => Some((2, false)),
        _ => None,
    }
}

fn resolve_stub_member<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    rv: &mut ReturnValue<'s, v8::Value>,
) -> Option<(IfaceDesc, MemberDesc, &'static str)> {
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((_reg, iface, member, _midx)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return None;
    };
    let mname = member_name_str(&member);
    if let Some((min_args, is_promise)) = stub_ladder_spec(iface.name, mname) {
        let ok = if is_promise {
            crate::webidl::finalize::finalize_ladders::check_min_args_promise(
                scope,
                rv,
                args.length(),
                min_args,
                iface.name,
                mname,
            )
        } else {
            crate::webidl::finalize::finalize_ladders::check_min_args(
                scope,
                args.length(),
                min_args,
                iface.name,
                mname,
            )
        };
        if !ok {
            return None;
        }
    }
    if !is_iface_instance(scope, args.this(), &iface) {
        illegal_invocation(scope);
        return None;
    }
    Some((iface, member, mname))
}

webidl_cb!(pub(crate) fn cb_stub_sync(scope, args, mut rv) -> Option<()> {
    let (iface, member, mname) = resolve_stub_member(scope, &args, &mut rv)?;
    if let MemberHandler::StubSync(ret) = member.handler
        && let Some(v) = stub_value(scope, ret, iface.name, mname) {
            rv.set(v);
        }
});

webidl_cb!(pub(crate) fn cb_stub_promise(scope, args, mut rv) -> Option<()> {
    let (iface, member, mname) = resolve_stub_member(scope, &args, &mut rv)?;
    if let MemberHandler::StubPromise(ret) = member.handler {
        emit_stub_promise(scope, ret, iface.name, mname, &mut rv);
    }
});
