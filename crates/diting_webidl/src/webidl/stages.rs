//! Ordered WebIDL snapshot installation stages (converges the 196 flat hooks
//! previously listed in `diting_js/build.rs` into 17 cohesive domain/stage entry
//! points while preserving the exact boot dependency order).

use v8::Local;

pub fn install_core_bootstrap(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::core::bootstrap::install_bootstrap(cs, global);
    super::dom::dom_shims_core::install_shallow_clone(cs, global);
    super::dom::dom_shims_core::install_mirror_select(cs, global);
    super::finalize::finalize_sweeps::apply_snapshot_sweeps(cs, global);
    super::dom::dom_shims_events::install_event_facade(cs, global);
    super::dom::dom_shims_core::install_document_membership(cs, global);
    super::finalize::finalize_window::apply_window_flags(cs, global);
    super::dom::dom_shims_core::install_scan_bridge(cs, global);
    super::finalize::finalize_window::apply_window_identity(cs, global);
    super::window::window_console::install_location_face(cs, global);
    super::core::runtime_shims::install_secure_context(cs, global);
    super::window::window_console::install_error_report(cs, global);
    super::window::console_img::install_console_format(cs, global);
    super::window::window_console::install_console_face(cs, global);
    super::dom::event_classes::install_event_classes(cs, global);
    super::core::runtime_shims::install_error_face(cs, global);
    super::fetch::abort_sse::install_abort_signals(cs, global);
}

pub fn install_dom_core(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::dom::inner_text::install_inner_text(cs, global);
    super::dom::dom_tokens_life::install_wrap_lifetime(cs, global);
    super::dom::domhit_prep::install_domhit(cs, global);
    super::dom::domcore_sub::install_domcore(cs, global);
    super::dom::dom_wrap_sel::install_domwrap(cs, global);
    super::dom::dom_tokens_life::install_domtokenlist(cs, global);
    super::perf::url_doc::install_domdocurl(cs, global);
    super::dom::dom_shims_core::install_html_input_conv(cs, global);
    super::dom::dom_shims_events::install_domattr(cs, global);
}

pub fn install_html_core(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::html::htmlelem_media_img::install_htmlelem(cs, global);
    super::html::html_table::install_html_table(cs, global);
    super::html::html_controls::install_html_controls(cs, global);
    super::dom::serializer::install_serializer(cs, global);
}

pub fn install_streams_and_async(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::streams::streams_core::install_streams(cs, global);
    super::core::async_shims::install_broadcastchannel(cs, global);
    super::core::runtime_shims::install_swc_stub(cs, global);
    super::streams::websocket::install_websocket(cs, global);
    super::cssom::computed_style::install_computed_style(cs, global);
    super::window::console_img::install_image_bitmap(cs, global);
    super::core::async_shims::install_filereader(cs, global);
    super::fetch::abort_sse::install_eventsource(cs, global);
    super::worker::clone_worker::install_sharedworker(cs, global);
    super::perf::dom_ua::install_ua_helpers(cs, global);
    super::cssom::font_presence::install_font_presence(cs, global);
    super::core::runtime_shims::install_network_information(cs, global);
    super::core::bchk_apis::install_bchk_apis(cs, global);
    super::perf::screen_cdp::install_screen_viewport(cs, global);
    super::fetch::fetch_helpers::install_fetch_helpers(cs, global);
    super::perf::history_mo::install_history_api(cs, global);
    super::worker::clone_worker::install_structured_clone(cs, global);
    super::perf::intl_date::install_intl_date_persona(cs, global);
}

pub fn install_cssom_and_elements(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::cssom::css_dom::install_css_names(cs, global);
    super::cssom::css_dom::install_dataset_style(cs, global);
    super::anim::anim_lifecycle::install_animation_lifecycle(cs, global);
    super::media::elem_media::install_element_internals(cs, global);
    super::dom::custom_elements::install_custom_elements(cs, global);
    super::dom::named_access::install_named_access(cs, global);
    super::dom::domhit_prep::install_insertion_prep(cs, global);
    super::core::runtime_shims::install_btoa_atob(cs, global);
    super::cssom::css_decl::install_css_style_decl(cs, global);
    super::window::window_shims::install_css_static_face(cs, global);
    super::iframe::iframe_registry::install_iframe_registry(cs, global);
    super::core::runtime_shims::install_idle_callbacks(cs, global);
}

pub fn install_fetch_and_forms_early(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::fetch::blob_form::install_blob_file(cs, global);
    super::html::transfer_usp::install_data_transfer(cs, global);
    super::fetch::blob_form::install_form_data(cs, global);
    super::html::transfer_usp::install_url_search_params(cs, global);
    super::core::webapi_shims::install_crypto_fallback(cs, global);
    super::perf::dom_ua::install_interaction_handlers(cs, global);
    super::dom::dom_shims_core::install_hover_bridges(cs, global);
    super::window::window_console::install_scroll_family(cs, global);
    super::window::window_shims::install_window_misc(cs, global);
    super::dom::dom_shims_events::install_nodelist(cs, global);
    super::perf::url_doc::install_url_face(cs, global);
    super::perf::history_mo::install_mutation_observer(cs, global);
    super::core::async_shims::install_resize_observer(cs, global);
    super::core::runtime_shims::install_node_filter(cs, global);
    super::html::forms_act::install_form_controls(cs, global);
    super::html::forms_act::install_form_activation(cs, global);
    super::dom::dom_shims_core::install_form_state(cs, global);
}

pub fn install_persona_and_timers(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::perf::dom_ua::install_dom_query(cs, global);
    super::security::fingerprint_init::install_fingerprint(cs, global);
    super::cssom::media_queries::install_media_queries(cs, global);
    super::perf::screen_cdp::install_cdp_emulation(cs, global);
    super::perf::dom_ua::install_blob_urls(cs, global);
    super::dom::dom_wrap_sel::install_input_selection(cs, global);
    super::dom::events_handlers::install_on_handlers_belt(cs, global);
    super::perf::timer_belt::install_timer_belt(cs, global);
    super::streams::text_codec::install_text_codec(cs, global);
    super::html::script_prep::install_script_prep(cs, global);
    super::perf::plugins::install_plugins(cs, global);
    super::window::window_shims::install_uadata(cs, global);
    super::perf::navigator_persona::install_navigator_persona(cs, global);
}

pub fn install_canvas_and_media_early(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::canvas::canvas_font::install_canvas_font(cs, global);
    super::canvas::path2d::install_path2d(cs, global);
    super::canvas::canvas2d_elem::install_canvas2d(cs, global);
    super::canvas::videoframe::install_videoframe(cs, global);
    super::canvas::webgl::install_webgl(cs, global);
    super::cssom::cssom_sheets::install_cssom_sheets(cs, global);
    super::dom::events_handlers::install_pointer_touch(cs, global);
    super::media::webrtc_sats::install_webrtc(cs, global);
    super::window::window_shims::install_location_nav(cs, global);
    super::cssom::css_dom::install_list_reflect(cs, global);
    super::dom::dom_shims_events::install_details_summary(cs, global);
    super::cssom::css_rects::install_css_register(cs, global);
    super::cssom::css_dom::install_css_decl_door(cs, global);
    super::core::runtime_shims::install_raf(cs, global);
    super::dom::dom_shims_core::install_computed_size(cs, global);
    super::html::form_validation::install_form_validation(cs, global);
    super::fetch::fetch_impl::install_fetch(cs, global);
}

pub fn install_workers_iframes_storage(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::media::audio_speech::install_audio_and_speech(cs, global);
    super::worker::worker_core::install_worker(cs, global);
    super::media::media_source::install_media_source(cs, global);
    super::iframe::iframe_win::install_iframe_realm(cs, global);
    super::dom::selection::install_range_selection(cs, global);
    super::storage::idb_factory::install_indexeddb(cs, global);
    super::core::webapi_shims::install_cookie_gate(cs, global);
}

pub fn install_dom_html_apis(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::core::prelude_bridge::install_prelude_bridge(cs, global);
    super::dom::event_subclasses::install_event_subclasses(cs, global);
    super::core::value_families::install_value_families(cs, global);
    super::canvas::canvas_api::install_canvas_api(cs, global);
    super::perf::notification_api::install_notification_api(cs, global);
    super::perf::sensor_api::install_sensor_api(cs, global);
    super::perf::idle_detector::install_idle_detector(cs, global);
    super::dom::webmcp_api::install_webmcp(cs, global);
    super::html::editctx_api::install_editctx_api(cs, global);
    super::storage::storage_api::install_storage_api(cs, global);
    super::cssom::fontface_api::install_fontface_api(cs, global);
    super::dom::treewalker_api::install_treewalker_api(cs, global);
    super::media::speech_api::install_speech_api(cs, global);
    super::dom::intersection_api::install_intersection_api(cs, global);
    super::dom::dom_patches_api::install_dom_patches_api(cs, global);
    super::dom::collections_api::install_collections_api(cs, global);
    super::dom::docmisc_api::install_docmisc_api(cs, global);
    super::dom::attributes_api::install_attributes_api(cs, global);
    super::dom::xpath_api::install_xpath_api(cs, global);
    super::dom::uievent_api::install_uievent_api(cs, global);
    super::fetch::fetchapi_api::install_fetchapi_api(cs, global);
    super::anim::anim_api::install_animation_api(cs, global);
    super::html::htmlelement_api::install_htmlelement_api(cs, global);
    super::dom::domsmall_api::install_domsmall_api(cs, global);
    super::dom::webmcp_api::install_webmcp_submit_event(cs, global);
    super::media::htmlmedia_api::install_htmlmedia_api(cs, global);
    super::html::htmlreflect_api::install_htmlreflect_api(
        cs,
        global,
        crate::webapi::reflect_gen::PLAN,
    );
}

pub fn install_crypto_net_perf(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::crypto::crypto_subtle::install_crypto_subtle(cs, global);
    super::crypto::ed25519::install_ed25519(cs, global);
    super::fetch::xhr::install_xhr(cs, global);
    super::dom::domparser::install_domparser(cs, global);
    super::perf::perf_api::install_performance(cs, global);
    super::finalize::finalize_window::apply_window_faces(cs, global);
    super::streams::message_port::install_message_port(cs, global);
    super::core::async_shims::install_fetch_probe(cs, global);
}

pub fn apply_surface_stage(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::finalize::finalize_surface::apply_global_surface(
        cs,
        global,
        &crate::webapi::finalize_gen::SURFACE,
    );
    super::media::elem_media::install_media_late(cs, global);
    super::window::extras_api::install_canvas_face(cs, global);
}

pub fn apply_interface_sweep_stage(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::finalize::finalize_sweeps::apply_interface_sweep(cs, global);
}

pub fn install_cssom_svg_gaps(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::cssom::css_rules_sheet::install_css_rules(cs, global);
    super::cssom::cssom_sheets::install_adopted_sheets(cs, global);
    super::window::webgaps_css_cookie::install_web_api_gaps(cs, global);
    super::html::datatransfer_fs::install_datatransfer_fs(cs, global);
    super::cssom::typedom_math::install_typedom_math(cs, global);
    super::svg::svg_elements::install_svg_root(cs, global);
    super::dom::document_gaps::install_document_gaps(cs, global);
    super::core::webapi_takeovers::install_range_lift(cs, global);
    super::perf::nav_api::install_navigation(cs, global);
    super::cssom::css_rects::install_client_rects(cs, global);
    super::core::webapi_takeovers::install_native_clone_hooks(cs, global);
    super::dom::event_hooks::install_event_hooks(cs, global);
    super::core::webapi_takeovers::install_video_color_space(cs, global);
    super::core::webapi_takeovers::install_idb_version_change_event(cs, global);
}

pub fn install_tail_and_security(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    super::window::extras_api::install_webgl_ext(cs, global);
    super::core::webapi_shims::install_speech_gaps(cs, global);
    super::core::webapi_takeovers::install_interest_for(cs, global);
    super::security::sanitizer::install_sanitizer(cs, global);
    super::window::tail_xslt_pseudo::install_tail_members(cs, global);
    super::core::webapi_shims::install_svg_tags(cs, global);
    super::window::extras_api::install_svg_filters(cs, global);
}

pub fn apply_prototype_ladders_and_mixins(
    cs: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
) {
    let fin = &crate::webapi::finalize_gen::FINALIZE;
    super::finalize::finalize_ladders::apply_ctor_ladders(cs, global);
    super::finalize::finalize_patches::apply_lift_own(cs, global, fin.lift_rw, fin.lift_ro);
    super::canvas::canvas2d_elem::install_offscreen_canvas2d(cs, global);
    super::finalize::finalize_patches::apply_demote_own(cs, global);
    super::finalize::finalize_patches::install_demote_own_fn(cs, global);
    super::finalize::finalize_patches::install_internal_names(cs, global, fin.internal_names);
    super::finalize::finalize_patches::apply_hide_priv(cs, global, fin.hide_priv);
    super::finalize::finalize_core::apply_mixin_fix(cs, global);
    super::core::install::patch_missing_segment(
        cs,
        global,
        super::core::registry::SEG_EMBEDDER,
        &crate::webapi::tables_gen::REGISTRY,
    );
    super::core::webapi_takeovers::install_text_cue(cs, global);
    super::storage::opfs::install_opfs(cs, global);
    super::finalize::finalize_core::apply_sym_fix(cs, global, fin.syms);
    super::finalize::finalize_window::apply_window_extras(cs, global);
    super::html::html_insert::install_html_insert(cs, global);
    super::core::webapi_shims::install_pi_attrs(cs, global);
}

pub fn apply_final_chrome_shape(cs: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let fin = &crate::webapi::finalize_gen::FINALIZE;
    super::finalize::finalize_core::apply_shape_fix(cs, global, fin.shapes);
    super::finalize::finalize_core::apply_version_prune(cs, global);
    super::finalize::finalize_window::install_and_run_window_accessors(cs, global);
    super::finalize::finalize_core::apply_window_order(cs, global, fin.window_order, false);
    super::finalize::finalize_core::install_reorder_window_fn(cs, global);
    super::finalize::finalize_window::apply_native_final_sweep(cs, global);
    super::security::fingerprint_init::bake_diting_init_static(cs, global);
}
