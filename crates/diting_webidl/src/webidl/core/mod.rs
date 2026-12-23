//! WebIDL `core` domain bindings.

pub(crate) mod async_shims;
pub(crate) mod b64;
pub(crate) mod bchk_apis;
pub(crate) mod bind;
pub(crate) mod bootstrap;
pub(crate) mod convert;
pub(crate) mod desc;
pub(crate) mod dispatch;
pub(crate) mod install;
pub(crate) mod observable;
pub(crate) mod observable_consumers;
pub(crate) mod observable_from;
pub(crate) mod observable_ops;
pub(crate) mod popup_opener;
pub(crate) mod prelude_bridge;
pub(crate) mod registry;
pub(crate) mod runtime_shims;
pub(crate) mod url_core;
pub(crate) mod url_core_compat;
pub(crate) mod v8_helpers;
pub(crate) mod v8_util;
pub(crate) mod value_families;
pub(crate) mod webapi_shims;
pub(crate) mod webapi_takeovers;
pub(crate) mod world_membrane;
