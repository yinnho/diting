// Text-encoding bridges. The op macro is the only name this file takes
// from the ops hub.
use super::state::SharedState;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use diting_ops::diting_op;
use diting_runtime::op_glue::{v8_set_bool, v8_set_str, EncodeError, FromV8Arg, ToV8Object};
use diting_runtime::state::OpState;

const MAX_STREAM_TEXT_DECODERS: usize = 1024;

pub(crate) struct TextDecodeReply {
    ok: bool,
    v: Option<String>,
}

impl TextDecodeReply {
    fn err() -> Self {
        Self { ok: false, v: None }
    }

    fn from_opt(opt: Option<String>) -> Self {
        match opt {
            Some(s) => Self {
                ok: true,
                v: Some(s),
            },
            None => Self::err(),
        }
    }
}

impl ToV8Object for TextDecodeReply {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let obj = v8::Object::new(scope);
        v8_set_bool(scope, obj, "ok", self.ok);
        if let Some(s) = self.v {
            v8_set_str(scope, obj, "v", &s);
        }
        Ok(obj.into())
    }
}

pub(crate) struct FormPairsArg(Vec<(String, String)>);

fn decode_pairs_arr(
    scope: &mut v8::PinScope<'_, '_>,
    arr: v8::Local<'_, v8::Array>,
) -> Vec<(String, String)> {
    const MAX_PAIRS: u32 = 1_000_000;
    let len = arr.length().min(MAX_PAIRS);
    let mut out = Vec::with_capacity((len as usize).min(1024));
    for i in 0..len {
        if scope.is_execution_terminating() {
            break;
        }
        let Some(item) = arr.get_index(scope, i) else {
            continue;
        };
        let Ok(pair) = v8::Local::<v8::Array>::try_from(item) else {
            continue;
        };
        let k = pair
            .get_index(scope, 0)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let v = pair
            .get_index(scope, 1)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        out.push((k, v));
    }
    out
}

impl FromV8Arg for FormPairsArg {
    fn from_v8_arg(scope: &mut v8::PinScope<'_, '_>, val: v8::Local<'_, v8::Value>) -> Self {
        if let Ok(arr) = v8::Local::<v8::Array>::try_from(val) {
            return Self(decode_pairs_arr(scope, arr));
        }
        if let Ok(s) = v8::Local::<v8::String>::try_from(val) {
            v8::tc_scope!(let tc, scope);
            if let Some(parsed) = v8::json::parse(tc, s) {
                if let Ok(arr) = v8::Local::<v8::Array>::try_from(parsed) {
                    return Self(decode_pairs_arr(tc, arr));
                }
            }
            if tc.has_caught() {
                tc.reset();
            }
        }
        Self(Vec::new())
    }
}

pub(crate) struct DecodedIframeDoc {
    text: String,
    charset: String,
    plain: bool,
}

impl ToV8Object for DecodedIframeDoc {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let obj = v8::Object::new(scope);
        v8_set_str(scope, obj, "text", &self.text);
        v8_set_str(scope, obj, "charset", &self.charset);
        v8_set_bool(scope, obj, "plain", self.plain);
        Ok(obj.into())
    }
}

/// Canonical (lowercased) WHATWG name for a TextDecoder label, or "" if the
/// label is unknown (the JS constructor turns "" into a RangeError).
#[diting_op]
#[string]
pub(crate) fn op_encoding_for_label(#[string] label: &str) -> String {
    diting_net::label_name(label).unwrap_or_default()
}

/// Decode bytes with a legacy/explicit encoding via encoding_rs. Returns
/// `{ ok: true, v: <string> }` or `{ ok: false }` (unknown label, or a fatal
/// decode error). The UTF-8 non-fatal common case is handled in JS without this op.
#[diting_op]
#[object]
pub(crate) fn op_text_decode(
    #[string] label: &str,
    #[buffer] bytes: &[u8],
    fatal: bool,
    ignore_bom: bool,
) -> TextDecodeReply {
    TextDecodeReply::from_opt(diting_net::decode_with_label(
        label, bytes, fatal, ignore_bom,
    ))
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
#[object]
pub(crate) fn op_text_decoder_stream(
    state: &OpState,
    id: u32,
    #[string] label: &str,
    #[buffer] bytes: &[u8],
    fatal: bool,
    ignore_bom: bool,
    stream: bool,
) -> TextDecodeReply {
    let Some(gs_rc) = state.try_borrow::<SharedState>().cloned() else {
        return TextDecodeReply::err();
    };
    let gs = gs_rc.borrow();
    let mut map = gs.text_decoders.borrow_mut();
    let mut dec = match map.remove(&id) {
        Some(existing) => existing,
        None => match diting_net::StreamTextDecoder::new(label, ignore_bom) {
            Some(d) => d,
            None => return TextDecodeReply::err(),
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
    TextDecodeReply::from_opt(result)
}

/// Serialize HTML `<form>` pairs as `application/x-www-form-urlencoded` using
/// `accept-charset` or `document.characterSet` via `encoding_rs`.
#[diting_op]
#[string]
pub(crate) fn op_form_urlencode_pairs(
    #[from_v8] pairs: FormPairsArg,
    #[string] accept_charset: &str,
    #[string] doc_encoding: &str,
) -> String {
    diting_net::form_urlencode_pairs(&pairs.0, accept_charset, doc_encoding)
}

/// Decode raw iframe HTTP response bytes (base64) with WHATWG charset detection
/// and single-BOM stripping, returning `{ text, charset, plain }`.
#[diting_op]
#[object]
pub(crate) fn op_decode_iframe_doc(
    #[string] b64: &str,
    #[string] content_type: &str,
    #[string] parent_encoding: &str,
) -> DecodedIframeDoc {
    let bytes = BASE64.decode(b64).unwrap_or_default();
    let ct_opt = (!content_type.is_empty()).then_some(content_type);
    let pe_opt = (!parent_encoding.is_empty()).then_some(parent_encoding);
    let (text, charset, plain) = diting_net::decode_iframe_document(&bytes, ct_opt, pe_opt);
    DecodedIframeDoc {
        text,
        charset: charset.to_string(),
        plain,
    }
}
