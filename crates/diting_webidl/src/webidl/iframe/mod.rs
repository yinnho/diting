//! WebIDL `iframe` domain bindings.

pub(crate) mod iframe_cleanup;
pub(crate) mod iframe_cleanup_extra;
pub(crate) mod iframe_context;
pub(crate) mod iframe_doc;
pub(crate) mod iframe_fast_apis;
mod iframe_html;
pub(crate) mod iframe_isolated;
pub(crate) mod iframe_module;
pub(crate) mod iframe_nav;
pub(crate) mod iframe_nav_api;
pub(crate) mod iframe_origin;
pub(crate) mod iframe_proto;
pub(crate) mod iframe_proto_scrub;
pub(crate) mod iframe_proxy;
pub(crate) mod iframe_registry;
pub(crate) mod iframe_runner;
pub(crate) mod iframe_runner_cb;
pub(crate) mod iframe_scripts;
pub(crate) mod iframe_win;
pub(crate) mod iframe_win_methods;
pub(crate) mod iframe_win_native;
pub(crate) mod iframe_write;
pub(crate) mod iframe_xo_globals;
pub(crate) mod iframe_xo_isolation;
mod iframe_xo_navigator;
pub(crate) mod iframe_xo_parity;
pub(crate) mod iframe_xo_wrap;
