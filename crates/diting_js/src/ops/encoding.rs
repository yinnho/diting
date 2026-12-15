// Text-encoding bridges. The op macro is the only name this file takes
// from the ops hub.
use super::state::SharedState;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use diting_ops::diting_op;
use diting_runtime::state::OpState;

const MAX_STREAM_TEXT_DECODERS: usize = 1024;

/// Canonical (lowercased) WHATWG name for a TextDecoder label, or "" if the
/// label is unknown (the JS constructor turns "" into a RangeError).
#[diting_op]
#[string]
pub(crate) fn op_encoding_for_label(#[string] label: &str) -> String {
    diting_net::label_name(label).unwrap_or_default()
}

/// Decode bytes with a legacy/explicit encoding via encoding_rs. Returns
/// {"ok":true,"v":<string>} or {"ok":false} (unknown label, or a fatal decode
/// error). The UTF-8 non-fatal common case is handled in JS without this op.
#[diting_op]
#[string]
pub(crate) fn op_text_decode(
    #[string] label: &str,
    #[buffer] bytes: &[u8],
    fatal: bool,
    ignore_bom: bool,
) -> String {
    match diting_net::decode_with_label(label, bytes, fatal, ignore_bom) {
        Some(s) => serde_json::json!({ "ok": true, "v": s }).to_string(),
        None => "{\"ok\":false}".to_string(),
    }
}

/// Re-encode a URL query component using a non-UTF-8 document encoding override
/// (the WHATWG "encoding override"). `query` is the already-UTF-8-decoded query
/// string; `label` the target charset; `special` whether the URL has a special
/// scheme (adds `'` to the percent-encode set). Returns the encoded query, or
/// the input unchanged if the label is unknown. Only called by the JS anchor
/// path when the document is non-UTF-8, so the UTF-8 hot path never reaches it.
#[diting_op]
#[string]
pub(crate) fn op_url_encode_query(
    #[string] query: &str,
    #[string] label: &str,
    special: bool,
) -> String {
    diting_net::url_encode_query(query, label, special).unwrap_or_else(|| query.to_string())
}

/// Stateful WHATWG streaming `TextDecoder.decode(bytes, { stream })` backed by
/// `encoding_rs::Decoder` stored per decoder ID in `OpGlobalState`.
#[diting_op]
#[string]
pub(crate) fn op_text_decoder_stream(
    state: &OpState,
    id: u32,
    #[string] label: &str,
    #[buffer] bytes: &[u8],
    fatal: bool,
    ignore_bom: bool,
    stream: bool,
) -> String {
    let Some(gs_rc) = state.try_borrow::<SharedState>().cloned() else {
        return "{\"ok\":false}".to_string();
    };
    let gs = gs_rc.borrow();
    let mut map = gs.text_decoders.borrow_mut();
    let mut dec = match map.remove(&id) {
        Some(existing) => existing,
        None => match diting_net::StreamTextDecoder::new(label, ignore_bom) {
            Some(d) => d,
            None => return "{\"ok\":false}".to_string(),
        },
    };
    let result = dec.decode(bytes, fatal, !stream);
    if stream && result.is_some() {
        if map.len() >= MAX_STREAM_TEXT_DECODERS {
            if let Some(&evict) = map.keys().next() {
                map.remove(&evict);
            }
        }
        map.insert(id, dec);
    }
    match result {
        Some(s) => serde_json::json!({ "ok": true, "v": s }).to_string(),
        None => "{\"ok\":false}".to_string(),
    }
}

/// Serialize HTML `<form>` pairs as `application/x-www-form-urlencoded` using
/// `accept-charset` or `document.characterSet` via `encoding_rs`.
#[diting_op]
#[string]
pub(crate) fn op_form_urlencode_pairs(
    #[string] pairs_json: &str,
    #[string] accept_charset: &str,
    #[string] doc_encoding: &str,
) -> String {
    let pairs: Vec<(String, String)> = serde_json::from_str(pairs_json).unwrap_or_default();
    diting_net::form_urlencode_pairs(&pairs, accept_charset, doc_encoding)
}

/// Decode raw iframe HTTP response bytes (base64) with WHATWG charset detection
/// and single-BOM stripping, returning JSON `{text, charset, plain}`.
#[diting_op]
#[string]
pub(crate) fn op_decode_iframe_doc(
    #[string] b64: &str,
    #[string] content_type: &str,
    #[string] parent_encoding: &str,
) -> String {
    let bytes = BASE64.decode(b64).unwrap_or_default();
    let ct_opt = (!content_type.is_empty()).then_some(content_type);
    let pe_opt = (!parent_encoding.is_empty()).then_some(parent_encoding);
    let (text, charset, plain) = diting_net::decode_iframe_document(&bytes, ct_opt, pe_opt);
    serde_json::json!({ "text": text, "charset": charset, "plain": plain }).to_string()
}
