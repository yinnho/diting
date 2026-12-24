//! WebIDL `worker` domain bindings.

pub(crate) mod clone_helpers;
pub(crate) mod clone_worker;
pub(crate) mod service_worker;
pub(crate) mod service_worker_boot;
pub(crate) mod service_worker_clients;
pub(crate) mod service_worker_fetch;
pub(crate) mod worker_classic;
pub(crate) mod worker_core;
pub(crate) mod worker_csp;
pub(crate) mod worker_csp_hooks;
pub(crate) mod worker_import_scripts;
pub(crate) mod worker_isolate;
pub(crate) mod worker_isolate_shared;
pub(crate) mod worker_loader;
pub(crate) mod worker_module_eval;
pub(crate) mod worker_module_v8;
pub(crate) mod worker_net;
pub(crate) mod worker_net_hooks;
pub(crate) mod worker_port_bc;
pub(crate) mod worker_scope;
pub(crate) mod worker_threaded;
pub(crate) mod worklet;
pub(crate) mod worklet_audio;
