//! Re-export shim to the unified [`crate::webidl::core::convert`] layer.
//! Kept temporarily while remaining `native/` modules migrate into `webidl`.

pub(crate) use crate::webidl::core::convert::{
    boolean, dom_string, fail, illegal_invocation as illegal, sequence, unrestricted_double,
};
