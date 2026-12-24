//! Extensions for HTTP messages in diting_wire_proto.

mod h1_reason_phrase;
mod informational;
mod preserve_header;
mod raw_headers;

pub use self::{
    h1_reason_phrase::ReasonPhrase,
    informational::{on_informational, ResponseFirstByte},
    preserve_header::{on_preserve_header, OnPreserveHeaderCallback},
    raw_headers::{RawExtraRequestHeaders, RawExtraResponseHeaders},
};
pub(crate) use self::{informational::OnInformational, preserve_header::OnPreserveHeader};
