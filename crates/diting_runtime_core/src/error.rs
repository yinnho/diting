//! Native JS error classification for `#[diting_op]` / `#[diting_op_yl]` return values.
//!
//! Engine-agnostic error box shared by V8 (`diting_runtime`) and Yinglong
//! (`diting_runtime_yl`).

use std::borrow::Cow;
use std::fmt;

/// Error value that can be mapped onto a native JS `Error` subclass by the
/// active runtime (`diting_runtime::op_glue::to_v8_error` or
/// `diting_runtime_yl::op_glue::to_yl_error`).
pub trait JsErrorClass: std::error::Error + Send + Sync + 'static {
    fn get_class(&self) -> Cow<'static, str>;
    fn get_message(&self) -> Cow<'static, str>;
}

/// Owned JS error class + message pair returned by fallible `#[diting_op]`s.
#[derive(Debug, Clone)]
pub struct JsErrorBox {
    class: Cow<'static, str>,
    message: Cow<'static, str>,
}

impl JsErrorBox {
    pub fn new(class: impl Into<Cow<'static, str>>, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            class: class.into(),
            message: message.into(),
        }
    }

    pub fn generic(message: impl Into<Cow<'static, str>>) -> Self {
        Self::new("Error", message)
    }

    pub fn type_error(message: impl Into<Cow<'static, str>>) -> Self {
        Self::new("TypeError", message)
    }

    pub fn range_error(message: impl Into<Cow<'static, str>>) -> Self {
        Self::new("RangeError", message)
    }

    pub fn get_class(&self) -> Cow<'static, str> {
        self.class.clone()
    }

    pub fn get_message(&self) -> Cow<'static, str> {
        self.message.clone()
    }
}

impl fmt::Display for JsErrorBox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for JsErrorBox {}

impl JsErrorClass for JsErrorBox {
    fn get_class(&self) -> Cow<'static, str> {
        self.class.clone()
    }

    fn get_message(&self) -> Cow<'static, str> {
        self.message.clone()
    }
}
