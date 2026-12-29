//! ops hub：mod 声明 + 跨族/跨 crate 桩 + our_decls 注册表。
//! 新 op 进对应族文件（state/script_start/dom*/layout_run/console/
//! fetch_ops/storage/nav/timers/svg 或既有子 mod），hub 只挂
//! 声明、桩和注册行——别再往这文件里写函数体（god-file 棘轮已退役 #75）。
pub(crate) use cors::{combined_cors_header_value, cors_response_allows};
#[cfg(feature = "screenshot")]
pub use dom_style::node_layout_rect;
pub(crate) use fetch_ops::{
    FETCH_REDIRECT_LIMIT, FetchCredentials, FetchSettlements,
    IDLE_NON_CDP_JS_BODY_TOTAL_BYTE_LIMIT, NON_CDP_JS_BODY_ENTRY_LIMIT, effective_js_body_limits,
    glob_match, op_fetch_url_body, trim_js_network_response_bodies,
};
#[cfg(feature = "screenshot")]
pub(crate) use layout_run::clear_thread_sheet_piece_cache;
#[cfg(feature = "screenshot")]
pub use layout_run::text_ink_extent;
#[cfg(feature = "screenshot")]
pub(crate) use layout_run::{export_computed_styles_map, with_computed_styles_map};
pub use nav::clear_sw_partition;
pub use state::{
    AbortOnDrop, DialogPause, DocumentPreloadOutcome, DocumentScriptPreload,
    INTERCEPT_RESOLUTION_TIMEOUT_MS, InterceptResolution, InterceptedRequest, JsNetworkEvent,
    JsState, ResourceTimingRecord, SharedState, StoredNetworkResponseBody, StoredSwRegistration,
};
pub(crate) use state::{RetainedNetworkBody, fetch_body_byte_limit};
pub use storage::clear_storage_partition;
pub(crate) use storage::flush_and_evict_idle_storage;
pub use storage::flush_local_storage_now;
#[cfg(test)]
pub(crate) use storage::reset_local_storage_for_tests;
#[cfg(test)]
use storage::storage_file;
#[cfg(feature = "screenshot")]
pub use storage::store_image_bytes;
pub(crate) use timers::{MAX_SLEEP_MS, op_sleep_body};

mod anim_selectors;
mod band;
#[cfg(feature = "screenshot")]
mod band_dirty;
mod canvas;
mod compression;
mod css;
#[cfg(feature = "screenshot")]
mod cssom_grid_cb;
mod curve448;
mod ecdsa;
pub(crate) mod ed25519;
mod encoding;
mod fetch_auth;
mod fetch_gate;
mod fetch_intercept;
mod fetch_stream;
pub use fetch_stream::LiveFetchStreamInfo;
pub(crate) use fetch_stream::snapshot_live_streams;
pub(crate) mod fetch_types;
mod fetch_walk;
mod fetch_walk_finalize;
#[cfg(feature = "screenshot")]
mod first_pseudo;
mod fonts;
mod props;
mod security_types;
mod text_geom;
mod webmcp;

#[cfg(feature = "screenshot")]
pub use band::{
    BandFrame, LiveCaptureFrame, LiveCaptureOptions, band_frame, band_frame_cut,
    band_frame_cut_with_text, band_frame_scaled, band_frame_subdoc, band_frame_subdoc_with_base,
    blit_rgba_clipped, capture_live_rgba, collect_missing_subdoc_images,
};
#[cfg(feature = "screenshot")]
pub use band_dirty::{BandDiffState, BandDirtyFrame, BandDirtyKind, DirtyStrip, band_frame_diff};
#[cfg(feature = "gpu")]
pub(crate) use canvas::{canvas_gpu_host, op_canvas_gpu_store};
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
mod crypto_aead;
mod crypto_argon2;
pub mod crypto_boring;
mod crypto_keccak;
mod crypto_mldsa;
mod crypto_pq_kem;
mod mlkem;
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
pub(crate) use fetch_client::select_vetted_fallback_client;
pub use fetch_client::{cached_request_client, cached_request_client_with_private};
pub(crate) use fetch_ops::fetch_ops_preload::tao_header_allows;
mod cssom_used;
mod cssom_value;
mod image_info;
mod inner_text;
pub(crate) use crypto_secret::{
    op_random_bytes, op_subtle_aes_cbc, op_subtle_aes_ctr, op_subtle_aes_gcm, op_subtle_aes_kw,
    op_subtle_digest, op_subtle_hkdf, op_subtle_hmac, pbkdf2_derive,
};
pub use fetch_gate::{validate_fetch_url, validate_fetch_url_with_private};
#[cfg(feature = "screenshot")]
pub(crate) use image_info::op_decode_image_rgba;
pub(crate) use image_info::op_image_info;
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
        compression::op_codec_create(),
        compression::op_codec_step(),
        compression::op_codec_drop(),
        svg::op_svg_path_len(),
        svg::op_svg_path_point(),
        dom_state::op_set_modal_dialog(),
        webmcp::op_set_tool_active(),
        dom::op_hit_test_point(),
        xpath::op_xpath_prefixes(),
        xpath::op_xpath_eval(),
        console::op_console_msg(),
        console::op_dialog(),
        script_start::op_script_prepare(),
        script_start::op_current_script_swap(),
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
        #[cfg(feature = "screenshot")]
        op_decode_image_rgba(),
        op_canvas_png(),
        op_canvas_jpeg(),
        #[cfg(feature = "screenshot")]
        op_canvas_store(),
        #[cfg(feature = "gpu")]
        op_canvas_gpu_store(),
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
        nav::op_bypass_service_worker(),
        nav::op_sw_state_flags(),
        nav::op_sw_list_regs(),
        nav::op_sw_store_reg(),
        nav::op_sw_remove_reg(),
        nav::op_sw_lookup_for_url(),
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
    ];
    // The async four ride the hand glue (promise stub + OpDriver spawn).
    decls.extend(crate::async_glue::all_decls());
    decls
}

mod console;
mod dom;
mod layout_host_impl;
pub(crate) use layout_host_impl::JsLayoutStyleHost;
mod dom_state;
mod dom_style;
mod dom_style_custom;
mod dom_style_snap;
mod fetch_ops;
pub use fetch_ops::fetch_ops_xhr_bg::{BgNetStats, bg_net_stats};
#[cfg(feature = "screenshot")]
mod hit_stacking;
mod hit_test;
#[cfg(feature = "screenshot")]
mod hover_reveal;
mod layout_run;
#[cfg(feature = "screenshot")]
mod mock_box;
mod nav;
mod script_start;
mod scrollbar_items;
mod security_ops;
mod state;
mod storage;
mod svg;
#[cfg(test)]
mod tests;
mod timers;
mod xpath;
