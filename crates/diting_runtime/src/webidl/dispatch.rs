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
    StubReturn, WebIdlRegistry,
};
use super::registry::{resolve_iface, resolve_member};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

type RawCb = unsafe extern "C" fn(*const FunctionCallbackInfo);

/// Fixed external references for the entire WebIDL binding kernel.
/// Append-only contract: never reorder or remove entries once snapshotted.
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
        super::finalize::cb_reorder_window as RawCb,
    ];
    refs.extend(super::finalize_window::window_external_refs());
    refs.extend(super::finalize_ladders::ladder_external_refs());
    refs.extend(super::finalize_patches::slot_external_refs());
    refs.extend(super::finalize_surface::surface_external_refs());
    refs.extend(super::finalize_sweeps::sweep_external_refs());
    refs.extend(super::reflect::reflect_external_refs());
    refs.extend(super::event_subclasses::event_sub_external_refs());
    refs.extend(super::value_families::value_family_external_refs());
    refs.extend(super::media_rtc_values::media_rtc_external_refs());
    refs.extend(super::canvas_api::canvas_api_external_refs());
    refs.extend(super::notification_api::notification_external_refs());
    refs.extend(super::sensor_api::sensor_external_refs());
    refs.extend(super::editctx_api::editctx_external_refs());
    refs.extend(super::storage_api::storage_external_refs());
    refs.extend(super::fontface_api::fontface_external_refs());
    refs.extend(super::fontface_api::fontface_extra_external_refs());
    refs.extend(super::treewalker_api::treewalker_external_refs());
    refs.extend(super::speech_api::speech_external_refs());
    refs.extend(super::intersection_api::intersection_external_refs());
    refs.extend(super::dom_patches_api::dom_patches_external_refs());
    refs.extend(super::collections_api::collections_external_refs());
    refs.extend(super::docmisc_api::docmisc_external_refs());
    refs.extend(super::attributes_api::attributes_external_refs());
    refs.extend(super::xpath_api::xpath_external_refs());
    refs.extend(super::uievent_api::uievent_external_refs());
    refs.extend(super::headers_api::headers_external_refs());
    refs.extend(super::fetchbody::fetchbody_external_refs());
    refs.extend(super::request_api::request_external_refs());
    refs.extend(super::fetchapi_api::fetchapi_external_refs());
    refs.extend(super::anim_effect::anim_effect_external_refs());
    refs.extend(super::anim_state::anim_state_external_refs());
    refs.extend(super::anim_api::anim_api_external_refs());
    refs.extend(super::stylemap_api::stylemap_external_refs());
    refs.extend(super::htmlelement_api::htmlelement_external_refs());
    refs.extend(super::domsmall_api::domsmall_external_refs());
    refs.extend(super::htmlmedia_api::htmlmedia_external_refs());
    refs.extend(super::prelude_bridge::prelude_bridge_external_refs());
    refs.extend(super::htmlreflect_api::htmlreflect_external_refs());
    refs.extend(super::runtime_shims::runtime_shims_external_refs());
    refs.extend(super::webapi_takeovers::webapi_takeovers_external_refs());
    refs.extend(super::tail_dom_canvas::tail_dom_canvas_external_refs());
    refs.extend(super::tail_canvas_range::tail_canvas_range_external_refs());
    refs.extend(super::tail_media_css::tail_media_css_external_refs());
    refs.extend(super::tail_transports::tail_transports_external_refs());
    refs.extend(super::tail_chrome157::tail_chrome157_external_refs());
    refs.extend(super::tail_xr_events::tail_xr_events_external_refs());
    refs.extend(super::tail_xslt_pseudo::tail_xslt_pseudo_external_refs());
    refs.extend(super::dom_shims_d1c::dom_shims_d1c_external_refs());
    refs.extend(super::webapi_shims_d1c::webapi_shims_d1c_external_refs());
    refs.extend(super::dom_shims_d1d::dom_shims_d1d_external_refs());
    refs.extend(super::window_shims_d1d::window_shims_d1d_external_refs());
    refs.extend(super::async_shims_d1d::async_shims_d1d_external_refs());
    refs.extend(super::css_dom_d1e::css_dom_d1e_external_refs());
    refs.extend(super::dom_ua_d1e::dom_ua_d1e_external_refs());
    refs.extend(super::blob_form_d1e::blob_form_d1e_external_refs());
    refs.extend(super::transfer_usp_d1e::transfer_usp_d1e_external_refs());
    refs.extend(super::datatransfer_fs::datatransfer_fs_external_refs());
    refs.extend(super::window_console_d1f::window_console_d1f_external_refs());
    refs.extend(super::abort_sse_d1f::abort_sse_d1f_external_refs());
    refs.extend(super::css_rects_d1f::css_rects_d1f_external_refs());
    refs.extend(super::elem_media_d1f::elem_media_d1f_external_refs());
    refs.extend(super::url_doc_d1g::url_doc_d1g_external_refs());
    refs.extend(super::dom_tokens_life_d1g::dom_tokens_life_d1g_external_refs());
    refs.extend(super::events_handlers_d1g::events_handlers_d1g_external_refs());
    refs.extend(super::console_img_d1g::console_img_d1g_external_refs());
    refs.extend(super::dom_wrap_sel_d1h::dom_wrap_sel_d1h_external_refs());
    refs.extend(super::css_decl_d1h::css_decl_d1h_external_refs());
    refs.extend(super::cssom_sheets_d1h::cssom_sheets_d1h_external_refs());
    refs.extend(super::plugins_d1h::plugins_d1h_external_refs());
    refs.extend(super::screen_cdp_d1h::screen_cdp_d1h_external_refs());
    refs.extend(super::clone_worker_d1h::clone_worker_d1h_external_refs());
    refs.extend(super::sanitizer_d1h::sanitizer_d1h_external_refs());
    refs.extend(super::extras_api_d1i::extras_api_d1i_external_refs());
    refs.extend(super::forms_act_d1i::forms_act_d1i_external_refs());
    refs.extend(super::history_mo_d1i::history_mo_d1i_external_refs());
    refs.extend(super::inner_text_d1i::inner_text_d1i_external_refs());
    refs.extend(super::fingerprint_init_d1j::fingerprint_init_d1j_external_refs());
    refs.extend(super::domhit_prep_d1j::domhit_prep_d1j_external_refs());
    refs.extend(super::event_hooks_d1j::event_hooks_d1j_external_refs());
    refs.extend(super::nav_core_d1j::nav_core_d1j_external_refs());
    refs.extend(super::nav_api_d1j::nav_api_d1j_external_refs());
    refs.extend(super::world_membrane::world_membrane_external_refs());
    refs.extend(super::fetch_helpers_d1j::fetch_helpers_d1j_external_refs());
    refs.extend(super::ed25519_d1j::ed25519_d1j_external_refs());
    refs.extend(super::videoframe_d1j::videoframe_d1j_external_refs());
    refs.extend(super::path2d_d1j::path2d_d1j_external_refs());
    refs.extend(super::domparser_d1k::domparser_d1k_external_refs());
    refs.extend(super::text_codec_d1k::text_codec_d1k_external_refs());
    refs.extend(super::document_gaps_d1k::document_gaps_d1k_external_refs());
    refs.extend(super::event_classes_d1k::event_classes_d1k_external_refs());
    refs.extend(super::streams_d1k::streams_d1k_external_refs());
    refs.extend(super::streams_qs_d1k::streams_qs_external_refs());
    refs.extend(super::message_port_d1k::message_port_d1k_external_refs());
    refs.extend(super::form_validation_d1k::form_validation_d1k_external_refs());
    refs.extend(super::websocket_d1k::websocket_d1k_external_refs());
    refs.extend(super::media_queries_d1l::media_queries_d1l_external_refs());
    refs.extend(super::named_access_d1l::named_access_d1l_external_refs());
    refs.extend(super::html_table_d1l::html_table_d1l_external_refs());
    refs.extend(super::html_insert_d1l::html_insert_d1l_external_refs());
    refs.extend(super::iframe_registry_d1l::iframe_registry_d1l_external_refs());
    refs.extend(super::script_prep_d1l::script_prep_d1l_external_refs());
    refs.extend(super::fetch_d1l::fetch_d1l_external_refs());
    refs.extend(super::font_presence_d1l::font_presence_d1l_external_refs());
    refs.extend(super::bchk_apis_d1m::bchk_apis_d1m_external_refs());
    refs.extend(super::serializer_d1m::serializer_d1m_external_refs());
    refs.extend(super::typedom_math_d1m::typedom_math_d1m_external_refs());
    refs.extend(super::canvas_font_d1m::canvas_font_d1m_external_refs());
    refs.extend(super::intl_date_d1m::intl_date_d1m_external_refs());
    refs.extend(super::navigator_persona_d1m::navigator_persona_d1m_external_refs());
    refs.extend(super::css_rules_d1m::css_rules_d1m_external_refs());
    refs.extend(super::worker_d1m::worker_d1m_external_refs());
    refs.extend(super::service_worker_d2::service_worker_d2_external_refs());
    refs.extend(super::service_worker_fetch_d2::service_worker_fetch_d2_external_refs());
    refs.extend(super::custom_elements_d1n::custom_elements_d1n_external_refs());
    refs.extend(super::webgl_ext_d1n::webgl_ext_d1n_external_refs());
    refs.extend(super::webgl_d1n::webgl_d1n_external_refs());
    refs.extend(super::range_d1n::range_d1n_external_refs());
    refs.extend(super::selection_d1n::selection_d1n_external_refs());
    refs.extend(super::media_source_d1n::media_source_d1n_external_refs());
    refs.extend(super::iframe_doc_d1n::iframe_doc_d1n_external_refs());
    refs.extend(super::iframe_nav_api::iframe_nav_api_external_refs());
    refs.extend(super::iframe_nav_d1n::iframe_nav_d1n_external_refs());
    refs.extend(super::iframe_win_d1n::iframe_win_d1n_external_refs());
    refs.extend(super::html_controls_d1n::html_controls_d1n_external_refs());
    refs.extend(super::html_controls_sel_d1n::html_controls_sel_d1n_external_refs());
    refs.extend(super::audio_nodes_d1n::audio_nodes_d1n_external_refs());
    refs.extend(super::audio_ctx_d1n::audio_ctx_d1n_external_refs());
    refs.extend(super::audio_speech_d1n::audio_speech_d1n_external_refs());
    refs.extend(super::timer_wheel_d1n::timer_wheel_d1n_external_refs());
    refs.extend(super::timer_belt_d1n::timer_belt_d1n_external_refs());
    refs.extend(super::anim_lifecycle_d1n::anim_lifecycle_external_refs());
    refs.extend(super::anim_transition_d1n::anim_transition_external_refs());
    refs.extend(super::perf_entries_d1n::perf_entries_external_refs());
    refs.extend(super::perf_observer_d1n::perf_observer_external_refs());
    refs.extend(super::perf_api_d1n::perf_api_external_refs());
    refs.extend(super::xhr_d1n::xhr_external_refs());
    refs.extend(super::xhr_gate_d1n::xhr_gate_external_refs());
    refs.extend(super::webrtc_media_d1n::webrtc_media_external_refs());
    refs.extend(super::opfs_d1q::opfs_d1q_external_refs());
    refs.extend(super::webrtc_pc_d1n::webrtc_pc_external_refs());
    refs.extend(super::webrtc_sats_d1n::webrtc_sats_external_refs());
    refs.extend(super::webgaps_core_d1n::webgaps_core_external_refs());
    refs.extend(super::webgaps_rtc_d1n::webgaps_rtc_external_refs());
    refs.extend(super::webgaps_css_cookie_d1n::webgaps_css_cookie_external_refs());
    refs.extend(super::canvas2d_text_d1o::canvas2d_text_external_refs());
    refs.extend(super::canvas2d_draw_d1o::canvas2d_draw_external_refs());
    refs.extend(super::canvas2d_elem_d1o::canvas2d_elem_external_refs());
    refs.extend(super::idb_keys_d1p::idb_keys_external_refs());
    refs.extend(super::idb_range_d1p::idb_range_external_refs());
    refs.extend(super::idb_tx_d1p::idb_tx_external_refs());
    refs.extend(super::idb_cursor_d1p::idb_cursor_external_refs());
    refs.extend(super::idb_store_d1p::idb_store_external_refs());
    refs.extend(super::idb_db_index_d1p::idb_db_index_external_refs());
    refs.extend(super::idb_factory_d1p::idb_factory_external_refs());
    refs.extend(super::crypto_keys_d1p::crypto_keys_external_refs());
    refs.extend(super::crypto_asym_d1p::crypto_asym_external_refs());
    refs.extend(super::crypto_cipher_kdf_d1p::crypto_cipher_kdf_external_refs());
    refs.extend(super::crypto_sign_gen_d1p::crypto_sign_gen_external_refs());
    refs.extend(super::crypto_subtle_d1p::crypto_subtle_external_refs());
    refs.extend(super::computed_style_d1q::computed_style_external_refs());
    refs.extend(super::svg_values_d1q::svg_values_external_refs());
    refs.extend(super::svg_geom_d1q::svg_geom_external_refs());
    refs.extend(super::svg_point_list_d1q::svg_point_list_external_refs());
    refs.extend(super::svg_lists_d1q::svg_lists_external_refs());
    refs.extend(super::svg_animated_d1q::svg_animated_external_refs());
    refs.extend(super::svg_elements_d1q::svg_elements_external_refs());
    refs.extend(super::htmlelem_core_d2::htmlelem_core_external_refs());
    refs.extend(super::htmlelem_form_iframe_d2::htmlelem_form_iframe_external_refs());
    refs.extend(super::htmlelem_svg_canvas_d2::htmlelem_svg_canvas_external_refs());
    refs.extend(super::htmlelem_media_img_d2::htmlelem_media_img_external_refs());
    refs.extend(super::bootstrap_d2::bootstrap_external_refs());
    refs.extend(super::domcore_node_d2::domcore_node_external_refs());
    refs.extend(super::domcore_node_d2::domcore_node_pos_external_refs());
    refs.extend(super::domcore_chardata_d2::domcore_chardata_external_refs());
    refs.extend(super::domcore_elem_d2::domcore_elem_external_refs());
    refs.extend(super::domcore_elem_query_d2::domcore_elem_query_external_refs());
    refs.extend(super::domcore_elem_ext_d2::domcore_elem_ext_external_refs());
    refs.extend(super::domcore_elem_box_d2::domcore_elem_box_external_refs());
    refs.extend(super::domcore_doc_d2::domcore_doc_external_refs());
    refs.extend(super::domcore_doc_ops_d2::domcore_doc_ops_external_refs());
    refs.extend(super::domcore_sub_d2::domcore_sub_external_refs());
    refs.extend(super::domcore_sub_d2::domcore_sub_extra_external_refs());
    refs.extend(super::idle_detector::idle_detector_external_refs());
    refs.extend(super::webmcp_api::webmcp_external_refs());
    refs.extend(super::live_collections::live_collections_external_refs());
    refs.extend(super::geometry_utils_d2::geometry_utils_external_refs());
    refs.extend(super::csp_report_d2::csp_report_d2_external_refs());
    refs.extend(super::trusted_types_sinks_d2::trusted_types_sinks_d2_external_refs());
    refs.extend(super::perf_rt_d2::perf_rt_d2_external_refs());
    refs.extend(super::css_state_d2::css_state_d2_external_refs());
    refs.extend(super::domcore_move_before_d2::domcore_move_before_external_refs());
    refs.extend(super::collections_static_nl::collections_static_nl_external_refs());
    refs.extend(super::range_mut_d1n::range_mut_d1n_external_refs());
    refs.extend(super::html_controls_label_d1n::html_controls_label_d1n_external_refs());
    refs.extend(super::forms_act_d1i::forms_act_reset_external_refs());
    refs.extend(super::anim_interp_d2::anim_interp_d2_external_refs());
    refs.extend(super::worklet_d2::worklet_d2_external_refs());
    refs.extend(super::js_nav_d2::js_nav_d2_external_refs());
    refs.extend(super::ws_stream_d2::ws_stream_d2_external_refs());
    refs.extend(crate::dom_wrapper::dom_wrapper_external_refs());
    refs.into_iter()
        .map(|f| v8::ExternalReference { function: f })
        .collect()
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

/// Resolve a JS object to its native WebIDL backing object:
/// - Ordinary (non-Proxy) objects return `Some(obj)`.
/// - Diting-owned platform Proxies unwrap to their underlying target without
///   invoking JS traps.
/// - Author `new Proxy(...)` and revoked Proxies return `None` without
///   invoking any `getPrototypeOf` / `get` traps.
#[inline]
pub fn unwrap_platform_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let mut obj = Local::new(scope, obj);
    let mut hops = 0u8;
    while obj.is_proxy() {
        if hops >= 2 {
            return None;
        }
        hops += 1;
        let proxy = Local::<v8::Proxy>::try_from(obj).ok()?;
        if proxy.is_revoked() {
            return None;
        }
        let handler = Local::<v8::Object>::try_from(proxy.get_handler(scope)).ok()?;
        if handler.is_proxy() {
            return None;
        }
        let key = platform_proxy_priv_key(scope);
        if handler.has_private(scope, key) != Some(true) {
            return None;
        }
        obj = Local::<v8::Object>::try_from(proxy.get_target(scope)).ok()?;
    }
    Some(obj)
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
        let pk = v8::String::new(scope, "prototype").unwrap();
        let Some(proto) = global
            .get(scope, k.into())
            .and_then(|c| Local::<v8::Object>::try_from(c).ok())
            .and_then(|c| c.get(scope, pk.into()))
            .and_then(|p| Local::<v8::Object>::try_from(p).ok())
        else {
            return false;
        };
        let mut cur = obj.get_prototype(scope);
        while let Some(p) = cur {
            if p.strict_equals(proto.into()) {
                return true;
            }
            let Ok(po) = Local::<v8::Object>::try_from(p) else {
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

fn root_of(reg: &'static WebIdlRegistry, mut iface_idx: usize) -> &'static IfaceDesc {
    while let Some(p) = reg.ifaces[iface_idx].parent {
        iface_idx = p as usize;
    }
    &reg.ifaces[iface_idx]
}

fn value_slots_of(iface: &'static IfaceDesc) -> Option<&'static [SlotDesc]> {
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
        StubReturn::EmptyStr => Some(v8::String::new(scope, "").unwrap().into()),
        StubReturn::Str(s) => Some(v8::String::new(scope, s).unwrap().into()),
        StubReturn::EmptyArray => Some(v8::Array::new(scope, 0).into()),
        StubReturn::EmptyObject => Some(v8::Object::new(scope).into()),
        StubReturn::SupportedFalse => {
            let o = v8::Object::new(scope);
            let k = v8::String::new(scope, "supported").unwrap();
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

pub(crate) unsafe extern "C" fn cb_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((_reg, iface, _idx)) = resolve_iface(raw) else {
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
    let mut rv = ReturnValue::from_function_callback_info(info);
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
            func(scope, &args, iface, &mut rv);
        }
    }
}

pub(crate) unsafe extern "C" fn cb_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    illegal_constructor(scope);
}

pub(crate) unsafe extern "C" fn cb_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((reg, iface, member)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let mut rv = ReturnValue::from_function_callback_info(info);
    match member.handler {
        MemberHandler::NativeGet(get_fn) | MemberHandler::NativeGetSet(get_fn, _) => {
            if !is_iface_instance(scope, this, iface) {
                illegal_invocation(scope);
                return;
            }
            get_fn(scope, this, iface, member, &mut rv);
        }
        MemberHandler::ValueSlot { slot_idx, .. } => {
            let root = root_of(reg, member.iface_id as usize);
            let Some(slots) = value_slots_of(root) else {
                illegal_invocation(scope);
                return;
            };
            let Some(vals) = read_slots(scope, this, iface, slots) else {
                illegal_invocation(scope);
                return;
            };
            let js = slot_to_js(scope, &vals[slot_idx as usize]);
            rv.set(js);
        }
        MemberHandler::DerivedSlot(f) => {
            let root = root_of(reg, member.iface_id as usize);
            let Some(slots) = value_slots_of(root) else {
                illegal_invocation(scope);
                return;
            };
            let Some(vals) = read_slots(scope, this, iface, slots) else {
                illegal_invocation(scope);
                return;
            };
            let js = slot_to_js(scope, &f(&vals));
            rv.set(js);
        }
        MemberHandler::StubGetter(ret) | MemberHandler::StubGetSet(ret) => {
            if !is_iface_instance(scope, this, iface) {
                illegal_invocation(scope);
                return;
            }
            if let Some(v) = stub_value(scope, ret, iface.name, member_name_str(member)) {
                rv.set(v);
            }
        }
        _ => illegal_invocation(scope),
    }
}

pub(crate) unsafe extern "C" fn cb_setter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((reg, iface, member)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    match member.handler {
        MemberHandler::NativeGetSet(_, set_fn) => {
            if !is_iface_instance(scope, this, iface) {
                illegal_invocation(scope);
                return;
            }
            set_fn(scope, this, args.get(0), iface, member);
        }
        MemberHandler::ValueSlot {
            slot_idx,
            writable: true,
        } => {
            let root = root_of(reg, member.iface_id as usize);
            let Some(slots) = value_slots_of(root) else {
                illegal_invocation(scope);
                return;
            };
            let Some(mut vals) = read_slots(scope, this, iface, slots) else {
                illegal_invocation(scope);
                return;
            };
            let prefix = format!(
                "Failed to set the '{}' property on '{}'",
                member_name_str(member),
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
            let current_brand = this
                .get_internal_field(scope, 0)
                .and_then(|f| Local::<v8::Value>::try_from(f).ok())
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(i32::from(iface.brand_id)) as u16;
            write_slots(scope, this, current_brand, &vals);
        }
        MemberHandler::StubGetSet(_) => {
            if !is_iface_instance(scope, this, iface) {
                illegal_invocation(scope);
            }
        }
        _ => illegal_invocation(scope),
    }
}

pub(crate) unsafe extern "C" fn cb_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((reg, iface, member)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let mut rv = ReturnValue::from_function_callback_info(info);
    match member.handler {
        MemberHandler::NativeMethod(method_fn) => {
            if !is_iface_instance(scope, this, iface) {
                illegal_invocation(scope);
                return;
            }
            method_fn(scope, &args, iface, member, &mut rv);
        }
        MemberHandler::ToJson => {
            let root = root_of(reg, member.iface_id as usize);
            let Some(slots) = value_slots_of(root) else {
                illegal_invocation(scope);
                return;
            };
            let Some(vals) = read_slots(scope, this, root, slots) else {
                illegal_invocation(scope);
                return;
            };
            let obj = v8::Object::new(scope);
            let (start, len) = root.proto_members;
            let end = (start + len) as usize;
            for m in &reg.members[start as usize..end] {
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
}

pub(crate) unsafe extern "C" fn cb_static_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((_reg, iface, member)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return;
    };
    let mut rv = ReturnValue::from_function_callback_info(info);
    match member.handler {
        MemberHandler::StaticGet(get_fn) | MemberHandler::StaticGetSet(get_fn, _) => {
            get_fn(scope, args.this(), iface, member, &mut rv);
        }
        MemberHandler::StaticStubGetter(ret) => {
            if let Some(v) = stub_value(scope, ret, iface.name, member_name_str(member)) {
                rv.set(v);
            }
        }
        _ => illegal_invocation(scope),
    }
}

pub(crate) unsafe extern "C" fn cb_static_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((_reg, iface, member)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return;
    };
    if let MemberHandler::StaticGetSet(_, set_fn) = member.handler {
        set_fn(scope, args.this(), args.get(0), iface, member);
    }
}

pub(crate) unsafe extern "C" fn cb_static_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((_reg, iface, member)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return;
    };
    let mut rv = ReturnValue::from_function_callback_info(info);
    match member.handler {
        MemberHandler::StaticMethod(method_fn) => {
            method_fn(scope, &args, iface, member, &mut rv);
        }
        MemberHandler::StaticFactory {
            dict_name,
            dict_slots,
        } => {
            let fname = member_name_str(member);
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
            } else if let Ok(d) = Local::<v8::Object>::try_from(dict) {
                // WebIDL: dictionary members are read in lexicographic order.
                let mut order: Vec<usize> = (0..dict_slots.len()).collect();
                order.sort_by_key(|&i| dict_slots[i].name);
                for i in order {
                    let k = v8::String::new(scope, dict_slots[i].name).unwrap();
                    let Some(got) = d.get(scope, k.into()) else {
                        return;
                    };
                    let Some(n) = conv_slot(scope, got, dict_slots[i].default, true, &prefix)
                    else {
                        return;
                    };
                    vals[i] = n;
                }
            } else {
                throw_type_error(
                    scope,
                    &format!("{prefix}: The provided value is not of type '{dict_name}'."),
                );
                return;
            }
            let global = scope.get_current_context().global(scope);
            let k = v8::String::new(scope, iface.name).unwrap();
            let Some(c) = global.get(scope, k.into()) else {
                return;
            };
            let Ok(c) = Local::<v8::Function>::try_from(c) else {
                return;
            };
            let argv: Vec<Local<v8::Value>> = vals.iter().map(|n| slot_to_js(scope, n)).collect();
            if let Some(o) = c.new_instance(scope, &argv) {
                rv.set(o.into());
            }
        }
        MemberHandler::StaticStubSync(ret) => {
            if let Some(v) = stub_value(scope, ret, iface.name, member_name_str(member)) {
                rv.set(v);
            }
        }
        MemberHandler::StaticStubPromise(ret) => {
            emit_stub_promise(scope, ret, iface.name, member_name_str(member), &mut rv);
        }
        _ => illegal_invocation(scope),
    }
}

pub(crate) unsafe extern "C" fn cb_stub_sync(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((_reg, iface, member)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return;
    };
    if !is_iface_instance(scope, args.this(), iface) {
        illegal_invocation(scope);
        return;
    }
    if let MemberHandler::StubSync(ret) = member.handler {
        let mut rv = ReturnValue::from_function_callback_info(info);
        if let Some(v) = stub_value(scope, ret, iface.name, member_name_str(member)) {
            rv.set(v);
        }
    }
}

pub(crate) unsafe extern "C" fn cb_stub_promise(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let raw = args.data().int32_value(scope).unwrap_or(0);
    let Some((_reg, iface, member)) = resolve_member(raw) else {
        illegal_invocation(scope);
        return;
    };
    if !is_iface_instance(scope, args.this(), iface) {
        illegal_invocation(scope);
        return;
    }
    if let MemberHandler::StubPromise(ret) = member.handler {
        let mut rv = ReturnValue::from_function_callback_info(info);
        emit_stub_promise(scope, ret, iface.name, member_name_str(member), &mut rv);
    }
}
