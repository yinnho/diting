//! ops hub：mod 声明 + 跨族/跨 crate 桩 + our_decls 注册表。
//! 新 op 进对应族文件（state/script_start/dom*/layout_run/console/
//! fetch_ops/storage/nav/timers/url_ops/svg 或既有子 mod），hub 只挂
//! 声明、桩和注册行——别再往这文件里写函数体（god-file 棘轮已退役 #75）。
pub(crate) use cors::{combined_cors_header_value, cors_response_allows};
pub(crate) use fetch_ops::{
    effective_js_body_limits, glob_match, op_fetch_url_body, trim_js_network_response_bodies,
    FetchCredentials, FetchSettlements, FETCH_REDIRECT_LIMIT,
    IDLE_NON_CDP_JS_BODY_TOTAL_BYTE_LIMIT, NON_CDP_JS_BODY_ENTRY_LIMIT,
};
#[cfg(feature = "screenshot")]
pub(crate) use layout_run::clear_thread_sheet_piece_cache;
#[cfg(feature = "screenshot")]
pub(crate) use layout_run::export_computed_styles_map;
#[cfg(feature = "screenshot")]
pub use layout_run::text_ink_extent;
pub(crate) use state::{fetch_body_byte_limit, RetainedNetworkBody};
pub use state::{
    AbortOnDrop, DialogPause, DocumentPreloadOutcome, DocumentScriptPreload, InterceptResolution,
    InterceptedRequest, JsNetworkEvent, JsState, ResourceTimingRecord, SharedState,
    StoredNetworkResponseBody, StoredSwRegistration, INTERCEPT_RESOLUTION_TIMEOUT_MS,
};
pub use storage::clear_storage_partition;
pub(crate) use storage::flush_and_evict_idle_storage;
pub use storage::flush_local_storage_now;
#[cfg(test)]
pub(crate) use storage::reset_local_storage_for_tests;
#[cfg(test)]
use storage::storage_file;
#[cfg(feature = "screenshot")]
pub use storage::store_image_bytes;
pub(crate) use timers::{op_sleep_body, MAX_SLEEP_MS};

mod anim_selectors;
mod band;
mod canvas;
mod compression;
mod css;
mod curve448;
mod ecdsa;
mod ed25519;
mod encoding;
mod fetch_gate;
mod fetch_intercept;
mod fetch_stream;
mod fetch_walk;
mod fonts;
pub(crate) mod http_cache;
mod mo;
mod named_reg;
mod node_order;
mod props;
mod text_geom;
mod webmcp;

#[cfg(feature = "screenshot")]
pub use band::BandFrame;
#[cfg(feature = "screenshot")]
pub use band::{
    band_frame, band_frame_cut, band_frame_cut_with_text, band_frame_scaled, band_frame_subdoc,
};
pub(crate) use canvas::{op_canvas_jpeg, op_canvas_png};
#[cfg(feature = "screenshot")]
pub(crate) use canvas::{op_canvas_store, op_canvas_text};
pub(crate) use curve448::{
    op_subtle_ed448_check, op_subtle_ed448_public, op_subtle_ed448_sign, op_subtle_ed448_verify,
    op_subtle_x448_derive, op_subtle_x448_public,
};
pub(crate) use ecdsa::{
    op_subtle_ecdh_derive_bits, op_subtle_ecdsa_generate, op_subtle_ecdsa_import_private,
    op_subtle_ecdsa_import_public, op_subtle_ecdsa_sign, op_subtle_ecdsa_verify,
};
pub(crate) use ed25519::{
    op_subtle_ed25519_check, op_subtle_ed25519_public, op_subtle_ed25519_sign,
    op_subtle_ed25519_verify, op_subtle_x25519_derive, op_subtle_x25519_public,
};
mod mlkem;
pub(crate) use mlkem::{
    op_subtle_mlkem_decap, op_subtle_mlkem_encap, op_subtle_mlkem_generate, op_subtle_mlkem_public,
};
mod crypto_aead;
mod crypto_argon2;
mod crypto_keccak;
mod crypto_mldsa;
mod crypto_pq_kem;
pub(crate) use crypto_aead::{op_subtle_aes_ocb, op_subtle_chacha20_poly1305};
pub(crate) use crypto_argon2::op_subtle_argon2;
pub(crate) use crypto_keccak::{op_subtle_kmac, op_subtle_xof_digest};
pub(crate) use crypto_mldsa::{
    op_subtle_mldsa_generate, op_subtle_mldsa_public, op_subtle_mldsa_sign, op_subtle_mldsa_verify,
};
pub(crate) use crypto_pq_kem::{
    op_subtle_kem_decap, op_subtle_kem_encap, op_subtle_kem_generate, op_subtle_kem_public,
};
mod cors;
mod crypto_secret;
mod referrer;
pub use referrer::{fetch_referer, last_valid_referrer_token, resolve_referrer_policy_from};
mod fetch_client;
pub use fetch_client::cached_request_client;
pub(crate) use fetch_client::clear_fetch_client_cache;
pub(crate) use fetch_client::select_request_client;
mod cssom_used;
mod cssom_value;
mod image_info;
mod inner_text;
pub(crate) use crypto_secret::{
    op_random_bytes, op_subtle_aes_cbc, op_subtle_aes_ctr, op_subtle_aes_gcm, op_subtle_aes_kw,
    op_subtle_digest, op_subtle_hkdf, op_subtle_hmac, pbkdf2_derive,
};
pub use fetch_gate::validate_fetch_url;
pub(crate) use image_info::op_image_info;
mod video_info;
pub(crate) use video_info::op_video_info;
mod crypto_rsa;
pub(crate) use crypto_rsa::{
    op_subtle_rsa_import_pkcs8, op_subtle_rsa_import_private, op_subtle_rsa_import_public,
    op_subtle_rsa_import_spki, op_subtle_rsa_pkcs1v15_verify, op_subtle_rsa_pss_verify,
    rsa_generate_flat, rsa_oaep, rsa_pkcs1v15_sign, rsa_pss_sign,
};

/// The op table our own host installs (10d flip): every #[diting_op]
/// wrapper already returns OUR OpDecl, and the four async ops come in as
/// hand glue from `diting_js::async_glue` (op_fetch_url / op_sleep /
/// op_ws_open / op_ws_next_message). The list mirrors the retired
/// build_extension() entry-for-entry; the to_deno adapter and the
/// Extension wrapper died with the deno host.
pub fn our_decls() -> Vec<diting_runtime::op_reg::OpDecl> {
    let mut decls = vec![
        css::op_css_supports(),
        props::op_register_property(),
        dom::op_dom(),
        compression::op_inflate(),
        compression::op_codec_create(),
        compression::op_codec_step(),
        timers::op_clock_ms(),
        svg::op_svg_path_len(),
        svg::op_svg_path_point(),
        dom::op_shadow_attach(),
        dom::op_is_connected(),
        dom::op_parent_node(),
        dom::op_first_child(),
        dom::op_last_child(),
        dom::op_next_sibling(),
        dom::op_prev_sibling(),
        dom::op_node_type(),
        dom::op_node_name(),
        dom::op_tag_name(),
        dom::op_raw_tag_name(),
        dom::op_text_content(),
        dom::op_child_nodes(),
        dom::op_dom_mutation_epoch(),
        dom::op_element_children(),
        dom::op_element_nav(),
        dom::op_ancestor_local_name(),
        dom::op_closest_selector(),
        dom::op_matches_selector(),
        dom::op_get_attribute(),
        dom::op_get_element_by_id(),
        dom::op_create_element(),
        dom::op_create_text_node(),
        dom::op_create_comment_node(),
        dom::op_create_processing_instruction(),
        dom::op_create_doctype(),
        dom::op_doctype_info(),
        dom::op_set_attribute(),
        dom_named::op_named_resolve_batch(),
        dom::op_remove_attribute(),
        dom::op_set_text_content(),
        dom::op_set_element_text_fast(),
        dom::op_namespace_uri(),
        dom::op_document_url_typed(),
        dom::op_get_live_value(),
        dom::op_set_live_value(),
        dom::op_get_live_checked(),
        dom::op_set_live_checked(),
        dom::op_get_live_indeterminate(),
        dom::op_set_live_indeterminate(),
        dom::op_set_popover_open(),
        dom_state::op_set_modal_dialog(),
        dom_state::op_set_focus_visible(),
        dom_state::op_get_focus_state(),
        dom_state::op_set_user_interacted(),
        dom_state::op_set_active_node(),
        dom_state::op_selector_valid(),
        dom_state::op_selector_normalize(),
        dom_state::op_registered_prop_info(),
        dom_state::op_registered_prop_names(),
        dom_style_snap::op_dom_custom_prop(),
        dom_style_snap::op_dom_custom_props_all(),
        webmcp::op_set_tool_active(),
        dom::op_get_scroll_x(),
        dom::op_get_scroll_y(),
        dom::op_set_scroll_x(),
        dom::op_set_scroll_y(),
        dom::op_hit_test_point(),
        dom::op_query_selector(),
        dom::op_query_selector_all(),
        dom::op_document_body(),
        dom_cmds_scan::op_document_is_quirks(),
        dom::op_free_subtree(),
        xpath::op_xpath_prefixes(),
        xpath::op_xpath_eval(),
        console::op_console_msg(),
        console::op_dialog(),
        script_start::op_script_mark_started(),
        script_start::op_script_prepare(),
        script_start::op_current_script_swap(),
        script_start::op_current_script_get(),
        mo::op_mo_new(),
        mo::op_mo_observe(),
        mo::op_mo_disconnect(),
        mo::op_mo_notify(),
        mo::op_mo_flush_drain(),
        mo::op_mo_take_records(),
        dom_cmds_scan::op_scan_append(),
        dom_cmds_scan::op_scan_insert_before(),
        dom_cmds_scan::op_scan_remove(),
        dom_cmds_scan::op_scan_subtree(),
        script_start::op_script_async_clear(),
        script_start::op_script_async_cleared_q(),
        script_start::op_script_iorder_complete(),
        script_start::op_sheet_prepare(),
        script_start::op_sheet_link_reset(),
        script_start::op_dyn_script_fetch_begin(),
        script_start::op_dyn_script_fetch_end(),
        storage::op_fetch_record_failure(),
        fetch_ops::op_fetch_take(),
        fetch_ops::op_fetch_url_sync(),
        op_image_info(),
        op_video_info(),
        op_canvas_png(),
        op_canvas_jpeg(),
        #[cfg(feature = "screenshot")]
        op_canvas_store(),
        #[cfg(feature = "screenshot")]
        op_canvas_text(),
        storage::op_get_cookies(),
        storage::op_get_cookies_for(),
        storage::op_set_cookie(),
        storage::op_set_cookie_for(),
        storage::op_storage_epoch(),
        storage::op_storage_read(),
        storage::op_storage_write(),
        storage::op_idb_read(),
        storage::op_idb_write(),
        nav::op_navigate(),
        nav::op_history_jump_to(),
        nav::op_binding_called(),
        nav::op_bypass_service_worker(),
        nav::op_sw_state_flags(),
        nav::op_sw_list_regs(),
        nav::op_sw_store_reg(),
        nav::op_sw_remove_reg(),
        op_subtle_digest(),
        op_subtle_hmac(),
        op_subtle_aes_gcm(),
        op_subtle_aes_cbc(),
        op_subtle_aes_ctr(),
        op_subtle_aes_kw(),
        op_subtle_rsa_import_public(),
        op_subtle_rsa_import_spki(),
        op_subtle_rsa_import_private(),
        op_subtle_rsa_import_pkcs8(),
        op_subtle_rsa_pkcs1v15_verify(),
        op_subtle_rsa_pss_verify(),
        op_subtle_hkdf(),
        op_subtle_ecdsa_generate(),
        op_subtle_ecdsa_import_private(),
        op_subtle_ecdsa_import_public(),
        op_subtle_ecdh_derive_bits(),
        op_subtle_ecdsa_sign(),
        op_subtle_ecdsa_verify(),
        op_subtle_ed25519_check(),
        op_subtle_ed25519_public(),
        op_subtle_ed25519_sign(),
        op_subtle_ed25519_verify(),
        op_subtle_x25519_public(),
        op_subtle_x25519_derive(),
        op_subtle_ed448_check(),
        op_subtle_ed448_public(),
        op_subtle_ed448_sign(),
        op_subtle_ed448_verify(),
        op_subtle_x448_public(),
        op_subtle_x448_derive(),
        op_subtle_mlkem_generate(),
        op_subtle_mlkem_public(),
        op_subtle_mlkem_encap(),
        op_subtle_mlkem_decap(),
        op_subtle_xof_digest(),
        op_subtle_kmac(),
        op_subtle_chacha20_poly1305(),
        op_subtle_aes_ocb(),
        op_subtle_argon2(),
        op_subtle_kem_generate(),
        op_subtle_kem_public(),
        op_subtle_kem_encap(),
        op_subtle_kem_decap(),
        op_subtle_mldsa_generate(),
        op_subtle_mldsa_public(),
        op_subtle_mldsa_sign(),
        op_subtle_mldsa_verify(),
        op_random_bytes(),
        url_ops::op_url_parse(),
        url_ops::op_url_set(),
        url_ops::op_url_resolve(),
        crate::import_map::op_add_import_map(),
        encoding::op_encoding_for_label(),
        encoding::op_text_decode(),
        encoding::op_text_decoder_stream(),
        encoding::op_url_encode_query(),
        encoding::op_form_urlencode_pairs(),
        encoding::op_decode_iframe_doc(),
        crate::ws::op_ws_send(),
        crate::ws::op_ws_close(),
        crate::sse::op_sse_close(),
        security_ops::op_csp_add_meta(),
        security_ops::op_csp_add_header(),
        security_ops::op_csp_get_serialized(),
        security_ops::op_csp_allows_url(),
        security_ops::op_csp_allows_inline(),
        security_ops::op_csp_check_element(),
        security_ops::op_csp_take_violations(),
        security_ops::op_csp_eval_gate_state(),
        security_ops::op_csp_eval_check(),
        security_ops::op_csp_tt_sink_required(),
        security_ops::op_csp_tt_sink_violation(),
        security_ops::op_csp_tt_policy_check(),
        security_ops::op_csp_allows_framing(),
        security_ops::op_csp_report_frame_ancestors(),
        security_ops::op_csp_fetch_url_decl(),
        security_ops::op_csp_check_policy(),
        security_ops::op_csp_doc_report_only_check(),
        security_ops::op_sri_verify(),
        perf_ops::op_resource_timings_json(),
        perf_ops::op_clear_live_state(),
    ];
    // The async four ride the hand glue (promise stub + OpDriver spawn).
    decls.extend(crate::async_glue::all_decls());
    decls
}

mod console;
mod dom;
mod dom_cmds;
mod dom_cmds_scan;
mod dom_host_impl;
mod dom_named;
mod dom_scan;
pub(crate) use dom_host_impl::JsDomHost;
mod dom_state;
mod dom_style;
mod dom_style_snap;
mod fetch_ops;
mod hit_test;
#[cfg(feature = "screenshot")]
mod hover_reveal;
mod layout_run;
#[cfg(feature = "screenshot")]
mod mock_box;
mod nav;
mod perf_ops;
mod script_start;
mod scrollbar_items;
mod security_ops;
mod state;
mod storage;
mod svg;
#[cfg(test)]
mod tests;
mod timers;
mod url_ops;
mod xpath;
