//! Generic native WebIDL binding kernel (Layer 1 of `docs/WEBIDL-NATIVE-REFACTOR.md`).
//!
//! Provides a fixed-`external_refs`, data-driven V8 binding substrate:
//! - Static metadata descriptors ([`desc`]) supporting unlimited interfaces and
//!   members in exact Chrome 157 mixed order;
//! - Process-static multi-segment [`registry`] so `diting_runtime` stays
//!   dependency-pure (R1) while upper crates (`diting_js::webapi`) register
//!   full engine bindings directly into V8 snapshots and fresh realms;
//! - O(1) Euler-interval unforgeable brand checks and `(brand, handle)`
//!   internal-field accessors ([`dispatch`]);
//! - Complete WebIDL value conversions and Chrome-shaped error helpers ([`convert`]);
//! - Multi-realm installer ([`install`]) reusable for main realms and iframes;
//! - [`OpStateSlot`] isolate slot so native callbacks reach `OpState` (`DomTree`,
//!   `HttpClient`, etc.) directly without JS round-trips or closure captures.

pub mod abort_sse_d1f;
pub mod adopted_sheets_d1h;
pub mod anim_api;
pub mod anim_effect;
pub mod anim_interp_d2;
pub mod anim_lifecycle_d1n;
pub mod anim_math;
pub mod anim_state;
pub mod anim_sweep_d1n;
pub mod anim_transition_d1n;
mod anim_val_d2;
pub mod async_shims_d1d;
pub mod attributes_api;
pub mod audio_ctx_d1n;
pub mod audio_ctx_live_d1n;
pub mod audio_nodes_d1n;
pub mod audio_speech_d1n;
mod b64;
pub mod bchk_apis_d1m;
pub(crate) mod bind;
pub mod blob_form_d1e;
pub mod bootstrap_d2;
pub mod broadcast_channel_d1d;
pub mod cache_match_d1n;
pub mod canvas2d_draw_d1o;
pub mod canvas2d_elem_d1o;
pub mod canvas2d_raster_d1o;
pub mod canvas2d_text_d1o;
pub mod canvas_api;
pub mod canvas_font_d1m;
pub(crate) mod clone_helpers_d1h;
pub mod clone_worker_d1h;
pub mod collections_api;
mod collections_static_nl;
pub mod computed_style_d1q;
pub mod computed_style_norm_d1q;
pub mod computed_style_proxy_d1q;
pub mod computed_style_tables_d1q;
pub mod console_img_d1g;
pub mod convert;
pub mod crypto_asym_d1p;
pub mod crypto_cipher_kdf_d1p;
pub mod crypto_import_export_d1p;
pub mod crypto_kem_d1p;
pub mod crypto_keys_d1p;
pub mod crypto_sign_gen_d1p;
pub mod crypto_subtle_d1p;
pub mod csp_report_d2;
mod css_color;
pub mod css_decl_d1h;
pub mod css_dom_d1e;
pub mod css_rects_d1f;
pub mod css_rules_d1m;
mod css_rules_keyframes_d1m;
pub mod css_rules_parse_d1m;
pub mod css_rules_sheet_d1m;
pub mod css_state_d2;
pub mod cssom_sheets_d1h;
pub mod custom_elements_core_d1n;
pub mod custom_elements_d1n;
pub mod datatransfer_fs;
pub mod desc;
pub mod dispatch;
pub mod docmisc_api;
pub mod document_gaps_d1k;
pub mod dom_form_shims_d1c;
pub mod dom_names;
pub mod dom_patches_api;
pub mod dom_shims_d1c;
pub mod dom_shims_d1d;
pub mod dom_tokens_life_d1g;
pub mod dom_ua_d1e;
pub mod dom_wrap_sel_d1h;
pub mod domcore_chardata_d2;
pub mod domcore_doc_d2;
pub mod domcore_doc_impl_d2;
pub mod domcore_doc_ops_d2;
mod domcore_elem_aria_d2;
pub mod domcore_elem_attr_d2;
pub mod domcore_elem_box_d2;
pub mod domcore_elem_d2;
pub mod domcore_elem_ext_d2;
pub mod domcore_elem_mut_d2;
pub mod domcore_elem_query_d2;
mod domcore_elem_scroll_d2;
pub mod domcore_move_before_d2;
pub mod domcore_node_d2;
mod domcore_node_ns_d2;
pub mod domcore_node_tree_d2;
pub mod domcore_scan_d2;
pub mod domcore_sub_d2;
pub mod domhit_d1j;
pub mod domhit_prep_d1j;
pub mod domparser_d1k;
pub mod domsmall_api;
pub mod ed25519_d1j;
pub mod editctx_api;
pub mod elem_media_d1f;
pub mod event_classes_d1k;
pub mod event_hooks_d1j;
pub mod event_subclasses;
pub mod events_handlers_d1g;
pub mod eventsource_d1f;
pub mod extras_api_d1i;
pub mod face_d1q;
pub mod fetch_abort_d1l;
pub mod fetch_d1l;
pub mod fetch_helpers_d1j;
pub mod fetch_stream_d1l;
pub mod fetchapi_api;
pub mod fetchbody;
pub mod finalize;
pub mod finalize_ladders;
pub mod finalize_patches;
pub mod finalize_surface;
pub mod finalize_sweeps;
pub mod finalize_window;
pub mod fingerprint_init_d1j;
pub mod font_presence_d1l;
pub mod fontface_api;
mod fontface_load;
pub mod fontfaceset_api;
pub mod form_data_d1e;
pub mod form_validation_d1k;
pub mod forms_act_d1i;
pub mod geometry_utils_d2;
pub mod headers_api;
pub mod history_mo_d1i;
pub mod html_controls_d1n;
mod html_controls_label_d1n;
pub mod html_controls_sel_d1n;
pub mod html_dialog_d2;
pub mod html_form_submit_d2;
pub mod html_input_sanitize_d1n;
pub mod html_insert_d1l;
pub mod html_table_d1l;
pub mod htmlelem_core_d2;
pub mod htmlelem_form_iframe_d2;
pub mod htmlelem_iframe_d2;
pub mod htmlelem_img_win_d2;
pub mod htmlelem_media_img_d2;
pub mod htmlelem_sub_d2;
pub mod htmlelem_svg_canvas_d2;
pub mod htmlelement_api;
pub mod htmlelement_install;
pub mod htmlmedia_api;
pub mod htmlreflect_api;
pub mod htmlreflect_impl;
pub mod idb_cursor_d1p;
pub mod idb_db_index_d1p;
pub mod idb_factory_d1p;
pub mod idb_keys_d1p;
pub mod idb_persist_d1p;
pub mod idb_range_d1p;
pub mod idb_store_d1p;
pub mod idb_tx_d1p;
pub mod idle_detector;
pub mod iframe_doc_d1n;
mod iframe_mod_attrs_d1l;
pub mod iframe_nav_api;
pub mod iframe_nav_d1n;
pub mod iframe_proxy_d1n;
pub mod iframe_registry_d1l;
pub mod iframe_runner_d1l;
pub mod iframe_scripts_d1l;
pub mod iframe_win_d1n;
pub mod inner_text_d1i;
pub mod install;
pub mod intersection_api;
mod intersection_geom;
mod intersection_proj_d2;
pub mod intl_date_d1m;
mod intl_date_helpers_d1m;
pub mod js_nav_d2;
pub mod live_collections;
pub mod media_queries_d1l;
pub mod media_rtc_values;
pub mod media_source_d1n;
pub mod message_port_d1k;
pub mod mp4_scan_d1n;
pub mod named_access_d1l;
pub mod nav_activation_d1j;
pub mod nav_api_d1j;
pub mod nav_core_d1j;
pub mod navigator_persona_d1m;
pub mod navigator_subs_d1m;
pub mod notification_api;
mod observable_consumers_d2;
pub mod observable_d2;
mod observable_from_d2;
mod observable_ops_d2;
pub mod opfs_d1q;
pub mod path2d_d1j;
pub mod perf_api_d1n;
pub mod perf_entries_d1n;
pub mod perf_observer_d1n;
mod perf_popup_d1n;
pub mod perf_rt_d2;
pub mod plugins_d1h;
pub mod prelude_bridge;
pub mod range_d1n;
mod range_mut_d1n;
mod range_ops_d1n;
pub mod reflect;
pub mod reflect_elem_specs;
pub mod registry;
pub mod request_api;
pub mod runtime_shims;
pub mod sanitizer_d1h;
pub mod screen_cdp_d1h;
pub mod script_prep_d1l;
pub mod selection_d1n;
mod selection_text_d1n;
pub mod sensor_api;
pub mod serializer_d1m;
pub mod service_worker_d2;
pub mod service_worker_fetch_d2;
pub mod speech_api;
pub mod speech_types;
pub mod storage_api;
pub mod storage_partition_d1p;
pub mod streams_byob_d1k;
pub mod streams_d1k;
pub mod streams_pipe_d1k;
pub mod streams_qs_d1k;
pub mod streams_reader_d1k;
pub mod streams_ts_d1k;
pub mod streams_wt_d1k;
pub mod stylemap_api;
pub mod svg_animated_d1q;
pub mod svg_elements_d1q;
pub mod svg_elements_faces_d1q;
pub mod svg_geom_d1q;
pub mod svg_lists_d1q;
pub mod svg_point_list_d1q;
pub mod svg_root_elem_d1q;
pub mod svg_values_d1q;
pub mod tail_canvas_range;
pub mod tail_chrome157;
pub mod tail_dom_canvas;
pub mod tail_media_css;
pub mod tail_transports;
pub mod tail_xr_events;
pub mod tail_xslt_pseudo;
pub mod text_codec_d1k;
pub mod timer_belt_d1n;
pub mod timer_wheel_d1n;
pub mod transfer_usp_d1e;
pub mod treewalker_api;
pub mod trusted_types_d2;
pub mod trusted_types_sinks_d2;
pub mod typedom_math_d1m;
pub mod uievent_api;
pub mod uievent_defs;
pub(crate) mod url_core;
pub mod url_doc_d1g;
pub(crate) mod v8_util;
pub mod value_families;
pub mod videoframe_d1j;
pub mod webapi_shims_d1c;
pub mod webapi_takeovers;
pub mod webgaps_core_d1n;
pub mod webgaps_css_cookie_d1n;
pub mod webgaps_rtc_d1n;
pub mod webgl_d1n;
pub mod webgl_ext_d1n;
pub mod webgl_tables_d1n;
pub mod webmcp_api;
pub mod webmcp_form_js;
pub mod webmcp_js;
pub mod webrtc_media_d1n;
pub mod webrtc_pc_d1n;
pub mod webrtc_sats_d1n;
pub mod websocket_d1k;
pub mod window_console_d1f;
pub mod window_console_scroll_d1f;
pub mod window_shims_d1d;
pub mod worker_classic_d1m;
pub mod worker_csp_d1m;
pub mod worker_d1m;
mod worker_import_scripts_d1m;
pub mod worker_isolate_d1r;
pub mod worker_loader_d1m;
pub mod worker_module_d1m;
pub mod worker_module_eval_d1m;
pub mod worker_module_v8_d1m;
pub mod worker_net_d1m;
pub mod worker_port_bc_d1r;
pub mod worker_scope_d1m;
pub mod worker_threaded_d1r;
pub mod worklet_d2;
pub mod world_membrane;
mod ws_policy_d2;
pub mod ws_stream_d2;
pub mod xhr_d1n;
pub mod xhr_gate_d1n;
mod xhr_helpers_d1n;
mod xhr_resp_d1n;
mod xml_wellformed;
pub mod xpath_api;
pub mod xpath_bridge;

use diting_runtime::state::OpState;
use std::cell::RefCell;
use std::rc::Rc;

pub use abort_sse_d1f::{install_abort_signals, install_eventsource};
pub use anim_api::install_animation_api;
pub use anim_lifecycle_d1n::install_animation_lifecycle;
pub use async_shims_d1d::{
    install_broadcastchannel, install_fetch_probe, install_filereader, install_resize_observer,
};
pub use attributes_api::install_attributes_api;
pub use audio_speech_d1n::install_audio_and_speech;
pub use bchk_apis_d1m::install_bchk_apis;
pub use blob_form_d1e::{install_blob_file, install_form_data};
pub use bootstrap_d2::install_bootstrap;
pub use canvas2d_elem_d1o::{install_canvas2d, install_offscreen_canvas2d};
pub use canvas2d_text_d1o::{
    register_font_metrics_host, FontMeasureOut, FontMeasureReq, FontMetricsHost,
};
pub use canvas_api::install_canvas_api;
pub use canvas_font_d1m::install_canvas_font;
pub use clone_worker_d1h::{install_sharedworker, install_structured_clone};
pub use collections_api::install_collections_api;
pub use computed_style_d1q::install_computed_style;
pub use console_img_d1g::{install_console_format, install_image_bitmap};
pub use crypto_subtle_d1p::install_crypto_subtle;
pub use csp_report_d2::install_wasm_compile_streaming;
pub use css_decl_d1h::install_css_style_decl;
pub use css_dom_d1e::{
    install_css_decl_door, install_css_names, install_dataset_style, install_list_reflect,
};
pub use css_rects_d1f::{install_client_rects, install_css_register};
pub use css_rules_sheet_d1m::install_css_rules;
pub use cssom_sheets_d1h::{install_adopted_sheets, install_cssom_sheets};
pub use custom_elements_d1n::install_custom_elements;
pub use datatransfer_fs::install_datatransfer_fs;
pub use desc::{
    attr_flags, CtorFn, CtorKind, GetterFn, IfaceDesc, IfaceFlags, MemberDesc, MemberHandler,
    MemberKey, MethodFn, SetterFn, SlotDefault, SlotDesc, SlotVal, StubReturn, WebIdlRegistry,
    WellKnownSymbol, WindowEntry,
};
pub use dispatch::{external_refs, is_brand, is_iface_instance, read_handle, write_handle};
pub use docmisc_api::install_docmisc_api;
pub use document_gaps_d1k::install_document_gaps;
pub use dom_patches_api::install_dom_patches_api;
pub use dom_shims_d1c::{
    install_computed_size, install_document_membership, install_dom_op_tables, install_dom_parse,
    install_form_state, install_hover_bridges, install_html_input_conv, install_mirror_select,
    install_scan_bridge, install_shallow_clone,
};
pub use dom_shims_d1d::{
    install_details_summary, install_domattr, install_event_facade, install_nodelist,
};
pub use dom_tokens_life_d1g::{install_domtokenlist, install_wrap_lifetime};
pub use dom_ua_d1e::{
    install_blob_urls, install_dom_query, install_interaction_handlers, install_ua_helpers,
};
pub use dom_wrap_sel_d1h::{install_domwrap, install_input_selection};
pub use domcore_sub_d2::install_domcore;
pub use domhit_prep_d1j::{install_domhit, install_insertion_prep};
pub use domparser_d1k::install_domparser;
pub use domsmall_api::install_domsmall_api;
pub use ed25519_d1j::install_ed25519;
pub use editctx_api::install_editctx_api;
pub use elem_media_d1f::{install_element_internals, install_media_late};
pub use event_classes_d1k::install_event_classes;
pub use event_hooks_d1j::install_event_hooks;
pub use event_subclasses::install_event_subclasses;
pub use events_handlers_d1g::{install_on_handlers_belt, install_pointer_touch};
pub use extras_api_d1i::{
    install_canvas_face, install_svg_filters, install_webgl_ext, register_extras_host,
    CanvasBlankConst, ExtrasHost, SvgFilterIfaceSpec, SvgFilterKind, SvgFilterMember,
    WebGlExtMember, WebGlExtSpec,
};
pub use fetch_d1l::install_fetch;
pub use fetch_helpers_d1j::install_fetch_helpers;
pub use fetchapi_api::install_fetchapi_api;
pub use finalize::{
    apply_mixin_fix, apply_shape_fix, apply_sym_fix, apply_version_prune, apply_window_order,
    install_reorder_window_fn, register_window_order, ShapeIfaceSpec, ShapeKind, ShapeMemberSpec,
    SurfaceFinalize, SymAddSpec, SymAddVal, SymIfaceSpec,
};
pub use finalize_ladders::apply_ctor_ladders;
pub use finalize_patches::{
    apply_demote_own, apply_hide_priv, apply_lift_own, install_demote_own_fn,
    install_internal_names, PropListSpec,
};
pub use finalize_surface::{apply_global_surface, GlobalSurfaceSpec, NamedLenSpec, ThrowCtorSpec};
pub use finalize_sweeps::{apply_interface_sweep, apply_snapshot_sweeps};
pub use finalize_window::{
    apply_native_final_sweep, apply_window_extras, apply_window_faces, apply_window_flags,
    apply_window_identity, install_and_run_window_accessors,
};
pub use fingerprint_init_d1j::{
    bake_diting_init_static, install_diting_init, install_fingerprint, run_diting_init,
};
pub use font_presence_d1l::install_font_presence;
pub use fontface_api::install_fontface_api;
pub use form_validation_d1k::install_form_validation;
pub use forms_act_d1i::{install_form_activation, install_form_controls};
pub use history_mo_d1i::{install_history_api, install_mutation_observer};
pub use html_controls_d1n::install_html_controls;
pub use html_insert_d1l::install_html_insert;
pub use html_table_d1l::install_html_table;
pub use htmlelem_media_img_d2::install_htmlelem;
pub use htmlelement_api::install_htmlelement_api;
pub use htmlmedia_api::install_htmlmedia_api;
pub use htmlreflect_api::install_htmlreflect_api;
pub use idb_factory_d1p::install_indexeddb;
pub use idle_detector::install_idle_detector;
pub use iframe_registry_d1l::install_iframe_registry;
pub use iframe_win_d1n::install_iframe_realm;
pub use inner_text_d1i::install_inner_text;
pub use install::{install_all, install_segment, patch_missing_segment};
pub use intersection_api::install_intersection_api;
pub use intl_date_d1m::install_intl_date_persona;
pub use media_queries_d1l::install_media_queries;
pub use media_source_d1n::install_media_source;
pub use message_port_d1k::install_message_port;
pub use named_access_d1l::install_named_access;
pub use nav_api_d1j::install_navigation;
pub use navigator_persona_d1m::install_navigator_persona;
pub use notification_api::install_notification_api;
pub use observable_d2::install_observable;
pub use opfs_d1q::install_opfs;
pub use path2d_d1j::install_path2d;
pub use perf_api_d1n::install_performance;
pub use plugins_d1h::install_plugins;
pub use prelude_bridge::install_prelude_bridge;
pub use reflect::{
    install_reflect_fn, register_dom_pre_insert_probe, register_reflect_host, ConstGetterVal,
    PreInsertProbeFn, ReflectEntry, ReflectHost, ReflectIfacePlan, ReflectKind, ReflectSpec,
    WrapConv,
};
pub use registry::{register_embedder_registry, register_segment, SEG_BUILTIN, SEG_EMBEDDER};
pub use runtime_shims::{
    install_btoa_atob, install_error_face, install_idle_callbacks, install_lift_slot,
    install_network_information, install_node_filter, install_raf, install_secure_context,
    install_swc_stub,
};
pub use sanitizer_d1h::install_sanitizer;
pub use screen_cdp_d1h::{install_cdp_emulation, install_screen_viewport};
pub use script_prep_d1l::install_script_prep;
pub use selection_d1n::install_range_selection;
pub use sensor_api::install_sensor_api;
pub use serializer_d1m::install_serializer;
pub use speech_api::install_speech_api;
pub use storage_api::install_storage_api;
pub use streams_d1k::install_streams;
pub use svg_elements_d1q::install_svg_root;
pub use tail_xslt_pseudo::install_tail_members;
pub use text_codec_d1k::install_text_codec;
pub use timer_belt_d1n::install_timer_belt;
pub use transfer_usp_d1e::{install_data_transfer, install_url_search_params};
pub use treewalker_api::install_treewalker_api;
pub use typedom_math_d1m::install_typedom_math;
pub use uievent_api::install_uievent_api;
pub use url_doc_d1g::{install_domdocurl, install_url_face};
pub use value_families::install_value_families;
pub use videoframe_d1j::install_videoframe;
pub use webapi_shims_d1c::{
    install_cookie_gate, install_crypto_fallback, install_pi_attrs, install_speech_gaps,
    install_svg_tags,
};
pub use webapi_takeovers::{
    install_idb_version_change_event, install_interest_for, install_native_clone_hooks,
    install_range_lift, install_text_cue, install_video_color_space,
};
pub use webgaps_css_cookie_d1n::install_web_api_gaps;
pub use webgl_d1n::install_webgl;
pub use webmcp_api::{install_webmcp, install_webmcp_submit_event};
pub use webrtc_sats_d1n::install_webrtc;
pub use websocket_d1k::install_websocket;
pub use window_console_d1f::{
    install_console_face, install_error_report, install_location_face, install_scroll_family,
};
pub use window_shims_d1d::{
    install_css_static_face, install_location_nav, install_uadata, install_window_misc,
};
pub use worker_d1m::install_worker;
pub use xhr_d1n::install_xhr;
pub use xpath_api::install_xpath_api;

/// Isolate slot holding the shared [`OpState`] cell installed by [`crate::Vm`].
pub(crate) type OpStateSlot = Rc<RefCell<OpState>>;

/// Borrow the active realm's [`OpState`] from inside any native WebIDL callback.
///
/// Resolves from the active `RealmSlots` installed on the isolate when a `Vm`
/// context is entered, falling back to the legacy `OpStateSlot` if present.
/// Returns `None` if no `OpState` was installed on this context (e.g. during
/// snapshot bake or in a bare `Vm::new()` without ops).
pub fn with_op_state<R>(
    scope: &v8::Isolate,
    f: impl FnOnce(&Rc<RefCell<OpState>>) -> R,
) -> Option<R> {
    let mut f_opt = Some(f);
    if let Some(res) =
        diting_runtime::vm::with_op_state(scope, |slot| (f_opt.take().unwrap())(slot))
    {
        return Some(res);
    }
    let slot = scope.get_slot::<OpStateSlot>().cloned()?;
    Some((f_opt.take().unwrap())(&slot))
}
