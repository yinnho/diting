//! Native V8 ES Module engine for Dedicated and Shared Module Workers
//! (`new Worker(url, { type: "module" })` and `new SharedWorker(url, { type: "module" })`).
//!
//! Each module worker executes inside its own real isolated `v8::Context` whose
//! global object is the worker's `WorkerGlobalScope`, using V8's native
//! `compile_module`, `instantiate_module`, `evaluate`, `create_synthetic_module`
//! (for JSON modules), `import.meta`, and dynamic `import()`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use v8::{FunctionCallbackArguments, Local, ReturnValue};

use diting_runtime::modules::{
    eval_synthetic_default, parse_import_attributes, resolve_module_specifier_str,
    ChildCompileError, ChildModuleGraph, RequestedModuleType,
};

use super::worker_classic::{define_readonly_self, extract_data_url_mime, stamp_err_loc};
use super::worker_core::{
    call_method, log_console_error, mk_step_fn, promise_reject, promise_resolve,
};
use super::worker_module_eval::{cb_worker_mod_step, fire_bootstrap_fail};
use crate::webidl::core::v8_util::{as_fn, as_obj, prop_obj, prop_str, set_prop_str, webidl_cb};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::html::script_prep::decode_data_text_url_rust;
use diting_runtime::modules::is_javascript_mime_essence as is_worker_js_mime;

/// JS built-in intrinsics that must come from the worker's own `v8::Context`
/// rather than being copied from the parent Window context.
#[rustfmt::skip]
pub(crate) const REALM_INTRINSICS: &[&str] = &[
    "Object", "Array", "Function", "eval", "Promise", "Map", "Set", "WeakMap", "WeakSet",
    "Symbol", "Reflect", "Proxy", "JSON", "Math", "Date", "RegExp", "Error", "TypeError",
    "RangeError", "SyntaxError", "ReferenceError", "URIError", "EvalError", "Uint8Array",
    "Uint8ClampedArray", "Uint16Array", "Uint32Array", "Int8Array", "Int16Array", "Int32Array",
    "Float16Array", "Float32Array", "Float64Array", "BigInt64Array", "BigUint64Array",
    "ArrayBuffer", "DataView", "WebAssembly", "Intl", "self", "globalThis",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkerModKind {
    Dedicated,
    Shared,
}

pub(crate) struct WorkerModuleRealm {
    pub(crate) context: v8::Global<v8::Context>,
    pub(crate) main_context: v8::Global<v8::Context>,
    pub(crate) main_global: v8::Global<v8::Object>,
    pub(crate) owner: v8::Global<v8::Object>,
    pub(crate) root_url: String,
    pub(crate) credentials: String,
    pub(crate) referrer_policy: String,
    pub(crate) graph: ChildModuleGraph,
    pub(crate) in_flight: HashMap<(String, RequestedModuleType), v8::Global<v8::Promise>>,
    pub(crate) pending_resolvers: HashMap<u64, v8::Global<v8::PromiseResolver>>,
    pub(crate) next_resolver_id: u64,
}

#[derive(Default)]
pub(crate) struct WorkerModuleRegistry {
    next_id: u64,
    pub(crate) realms: HashMap<u64, WorkerModuleRealm>,
    pub(crate) by_global: HashMap<v8::Global<v8::Object>, u64>,
}

impl WorkerModuleRegistry {
    /// Clear `ContextAnnex` slots on every child worker module context and drop
    /// all `v8::Global`-bearing tables before context teardown.
    pub(crate) fn clear_with_scope(&mut self, scope: &mut v8::PinScope<'_, '_, ()>) {
        for realm in self.realms.values() {
            let local_ctx = Local::new(scope, &realm.context);
            local_ctx.clear_all_slots();
        }
        self.clear();
    }

    pub(crate) fn clear(&mut self) {
        self.realms.clear();
        self.by_global.clear();
    }
}

/// Evict and release any `WorkerModuleRealm` owned by `owner` (called from
/// `Worker.prototype.terminate()`, `self.close()`, and `SharedWorker` close).
pub(crate) fn dispose_for_owner(scope: &mut v8::PinScope<'_, '_>, owner: Local<'_, v8::Object>) {
    let Some(reg) = registry_from_scope(scope) else {
        return;
    };
    let matching_ids: Vec<u64> = {
        let borrow = reg.borrow();
        borrow
            .realms
            .iter()
            .filter_map(|(&id, realm)| {
                let ro = Local::new(scope, &realm.owner);
                ro.strict_equals(owner.into()).then_some(id)
            })
            .collect()
    };
    if matching_ids.is_empty() {
        return;
    }
    let cur_ctx = scope.get_current_context();
    let mut removed_ctxs = Vec::with_capacity(matching_ids.len());
    {
        let mut borrow = reg.borrow_mut();
        for id in &matching_ids {
            if let Some(realm) = borrow.realms.remove(id) {
                removed_ctxs.push(realm.context);
            }
        }
        borrow
            .by_global
            .retain(|_, rid| !matching_ids.contains(rid));
    }
    for ctx_g in removed_ctxs {
        let local_ctx = Local::new(scope, &ctx_g);
        if local_ctx != cur_ctx {
            local_ctx.clear_all_slots();
        }
    }
}

/// Remove any `WorkerModuleRealm` whose `v8::Context` matches `target_ctx`
/// (used when disposing a module ServiceWorker context).
pub(crate) fn dispose_for_context(
    scope: &mut v8::PinScope<'_, '_>,
    target_ctx: &v8::Global<v8::Context>,
) {
    let Some(reg) = registry_from_scope(scope) else {
        return;
    };
    let target_local = Local::new(scope, target_ctx);
    let mut borrow = reg.borrow_mut();
    let matching_ids: Vec<u64> = borrow
        .realms
        .iter()
        .filter_map(|(&id, realm)| {
            (Local::new(scope, &realm.context) == target_local).then_some(id)
        })
        .collect();
    for id in &matching_ids {
        borrow.realms.remove(id);
    }
    if !matching_ids.is_empty() {
        borrow
            .by_global
            .retain(|_, rid| !matching_ids.contains(rid));
    }
}

/// Register an already-created child worker `v8::Context` (e.g. a `{ type: "module" }`
/// ServiceWorker) into the `WorkerModuleRegistry` so `import.meta`, module resolution,
/// JSON/Text synthetic modules, and recursive static graph loading all work natively.
#[allow(clippy::too_many_arguments)]
pub(crate) fn register_external_module_realm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    wctx_g: v8::Global<v8::Context>,
    wg_g: v8::Global<v8::Object>,
    owner: Local<'s, v8::Object>,
    root_url: &str,
    credentials: &str,
    referrer_policy: &str,
) -> (WorkerModuleSlot, u64) {
    let reg = ensure_registry(scope);
    let main_ctx = scope.get_current_context();
    let realm_id = {
        let mut borrow = reg.borrow_mut();
        borrow.next_id += 1;
        let id = borrow.next_id;
        borrow.by_global.insert(wg_g, id);
        borrow.realms.insert(
            id,
            WorkerModuleRealm {
                context: wctx_g,
                main_context: v8::Global::new(scope, main_ctx),
                main_global: v8::Global::new(scope, global),
                owner: v8::Global::new(scope, owner),
                root_url: root_url.to_string(),
                credentials: credentials.to_string(),
                referrer_policy: referrer_policy.to_string(),
                graph: ChildModuleGraph::default(),
                in_flight: HashMap::new(),
                pending_resolvers: HashMap::new(),
                next_resolver_id: 0,
            },
        );
        id
    };
    (reg, realm_id)
}

pub(crate) type WorkerModuleSlot = Rc<RefCell<WorkerModuleRegistry>>;

fn ensure_registry(scope: &mut v8::PinScope<'_, '_>) -> WorkerModuleSlot {
    if let Some(realm) = crate::realm_state::ensure_realm_from_scope(scope) {
        let mut slot = realm.worker_modules.borrow_mut();
        return slot
            .get_or_insert_with(|| Rc::new(RefCell::new(WorkerModuleRegistry::default())))
            .clone();
    }
    if let Some(slot) = scope.get_slot::<WorkerModuleSlot>() {
        return slot.clone();
    }
    let reg = Rc::new(RefCell::new(WorkerModuleRegistry::default()));
    scope.set_slot::<WorkerModuleSlot>(reg.clone());
    reg
}

pub(crate) fn registry_from_scope(scope: &v8::PinScope<'_, '_>) -> Option<WorkerModuleSlot> {
    if let Some(realm) = crate::realm_state::realm_from_scope(scope) {
        return realm.worker_modules.borrow().clone();
    }
    scope.get_slot::<WorkerModuleSlot>().cloned()
}

fn realm_id_for_context(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<'_, v8::Context>,
) -> Option<u64> {
    let reg = registry_from_scope(scope)?;
    let borrow = reg.borrow();
    for (&id, realm) in &borrow.realms {
        let rc = Local::new(scope, &realm.context);
        if rc == ctx {
            return Some(id);
        }
    }
    None
}

fn current_worker_realm_id(scope: &mut v8::PinScope<'_, '_>) -> Option<u64> {
    let ctx = scope.get_current_context();
    realm_id_for_context(scope, ctx)
}

pub(crate) fn realm_id_for_global(
    scope: &mut v8::PinScope<'_, '_>,
    wself_raw: Local<'_, v8::Object>,
) -> Option<u64> {
    let reg = registry_from_scope(scope)?;
    let obj_g = v8::Global::new(scope, wself_raw);
    let borrow = reg.borrow();
    borrow.by_global.get(&obj_g).copied()
}

pub(crate) fn is_json_mime(raw: &str) -> bool {
    diting_runtime::modules::is_valid_json_mime(raw)
}

fn worker_json_eval_cb<'s>(
    context: Local<'s, v8::Context>,
    module: Local<'s, v8::Module>,
) -> Option<Local<'s, v8::Value>> {
    diting_runtime::op_reg::guard_v8_boundary(None, || {
        // SAFETY: V8 invokes synthetic-module evaluation callbacks with an active `context`.
        v8::callback_scope!(unsafe scope, context);
        let realm_id = realm_id_for_context(scope, context)?;
        let reg = registry_from_scope(scope)?;
        let mod_g = v8::Global::new(scope, module);
        let json_val_g = {
            let borrow = reg.borrow();
            borrow
                .realms
                .get(&realm_id)?
                .graph
                .synthetic_value_for_handle(&mod_g)
        };
        eval_synthetic_default(scope, module, json_val_g)
    })
}

pub(crate) fn worker_module_resolve_callback<'s>(
    context: Local<'s, v8::Context>,
    specifier: Local<'s, v8::String>,
    import_attributes: Local<'s, v8::FixedArray>,
    referrer: Local<'s, v8::Module>,
) -> Option<Local<'s, v8::Module>> {
    diting_runtime::op_reg::guard_v8_boundary(None, || {
        // SAFETY: V8 invokes module-resolve callbacks on the isolate thread with an active `context`.
        v8::callback_scope!(unsafe scope, context);
        let spec_s = specifier.to_rust_string_lossy(scope);
        let Some(realm_id) = realm_id_for_context(scope, context) else {
            let msg = v8_str(
                scope,
                &format!("Cannot resolve module \"{spec_s}\": unknown worker realm"),
            );
            scope.throw_exception(v8::Exception::type_error(scope, msg));
            return None;
        };
        let Some(reg) = registry_from_scope(scope) else {
            let msg = v8_str(
                scope,
                &format!("Cannot resolve module \"{spec_s}\": missing worker module registry"),
            );
            scope.throw_exception(v8::Exception::type_error(scope, msg));
            return None;
        };
        let target_g = {
            let borrow = reg.borrow();
            borrow.realms.get(&realm_id).and_then(|realm| {
                realm.graph.resolve_for_instantiate(
                    scope,
                    &spec_s,
                    import_attributes,
                    referrer,
                    false,
                )
            })
        };
        match target_g {
            Some(h) => Some(Local::new(scope, h)),
            None => {
                let msg = v8_str(scope, &format!("Cannot resolve module \"{spec_s}\""));
                scope.throw_exception(v8::Exception::type_error(scope, msg));
                None
            }
        }
    })
}

fn worker_import_meta_resolve_cb(
    scope: &mut v8::PinScope<'_, '_>,
    args: FunctionCallbackArguments<'_>,
    rv: ReturnValue,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, args, mut rv| {
        if args.length() < 1 {
            let msg = v8_str(
                scope,
                "Failed to execute 'resolve' on 'ImportMeta': 1 argument required, but only 0 present.",
            );
            scope.throw_exception(v8::Exception::type_error(scope, msg));
            return;
        }
        let Some(spec_js) = args.get(0).to_string(scope) else {
            return;
        };
        let spec = spec_js.to_rust_string_lossy(scope);
        let base = args.data().to_rust_string_lossy(scope);
        match resolve_module_specifier_str(&spec, &base) {
            Ok(u) => rv.set(v8_str(scope, &u).into()),
            Err(e) => {
                let msg = v8_str(scope, &e);
                scope.throw_exception(v8::Exception::type_error(scope, msg));
            }
        }
    });
}

/// Hook called from `modules::map::initialize_import_meta_object_callback`.
/// Returns `true` if `context`/`module` belongs to a worker module realm.
pub(crate) fn try_init_worker_import_meta(
    scope: &mut v8::PinCallbackScope<'_, '_>,
    context: Local<'_, v8::Context>,
    module: Local<'_, v8::Module>,
    meta: Local<'_, v8::Object>,
) -> bool {
    let Some(realm_id) = realm_id_for_context(scope, context) else {
        return false;
    };
    let Some(reg) = registry_from_scope(scope) else {
        return false;
    };
    let mod_g = v8::Global::new(scope, module);
    let url_opt = {
        let borrow = reg.borrow();
        borrow
            .realms
            .get(&realm_id)
            .and_then(|realm| realm.graph.url_for_handle(&mod_g).map(str::to_string))
    };
    let Some(url) = url_opt else {
        return false;
    };
    let url_k = v8_str(scope, "url");
    let url_v = v8_str(scope, &url);
    let _ = meta.create_data_property(scope, url_k.into(), url_v.into());
    if let Some(res_fn) = v8::Function::builder(worker_import_meta_resolve_cb)
        .data(url_v.into())
        .length(1)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let rk = v8_str(scope, "resolve");
        res_fn.set_name(rk);
        let _ = meta.create_data_property(scope, rk.into(), res_fn.into());
    }
    true
}

/// Hook called from `modules::dynamic::import_module_dynamically`.
/// Returns `Some(promise)` if the current V8 context is a worker module realm.
pub(crate) fn try_worker_dynamic_import<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_defined_options: Local<'s, v8::Data>,
    resource_name: Local<'s, v8::Value>,
    specifier: Local<'s, v8::String>,
    import_attributes: Local<'s, v8::FixedArray>,
) -> Option<Local<'s, v8::Promise>> {
    let realm_id = current_worker_realm_id(scope)?;
    let reg = registry_from_scope(scope)?;
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope);

    let spec_s = specifier.to_rust_string_lossy(scope);
    let host_opts =
        diting_runtime::modules::ScriptHostOptions::from_v8(scope, host_defined_options);
    let res_name_s = resource_name
        .is_string()
        .then(|| resource_name.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && !s.starts_with('<') && s != "undefined");

    let (resolved_res, main_ctx_g, main_global_g, owner_g) = {
        let borrow = reg.borrow();
        let Some(realm) = borrow.realms.get(&realm_id) else {
            let msg = v8_str(scope, "Worker module realm no longer exists");
            let _ = resolver.reject(scope, v8::Exception::type_error(scope, msg));
            return Some(promise);
        };
        let resolved_res = if host_opts.as_ref().is_some_and(|o| o.opaque_base) {
            url::Url::parse(&spec_s)
                .map(|u| u.to_string())
                .map_err(|_| {
                    format!("Failed to resolve relative module specifier \"{spec_s}\" against null base URL.")
                })
        } else {
            let referrer = host_opts
                .as_ref()
                .filter(|o| !o.base_url.is_empty())
                .map(|o| o.base_url.clone())
                .or(res_name_s)
                .unwrap_or_else(|| realm.root_url.clone());
            resolve_module_specifier_str(&spec_s, &referrer)
        };
        (
            resolved_res,
            realm.main_context.clone(),
            realm.main_global.clone(),
            realm.owner.clone(),
        )
    };

    let resolved_url = match resolved_res {
        Ok(u) => u,
        Err(e) => {
            let msg = v8_str(scope, &e);
            let _ = resolver.reject(scope, v8::Exception::type_error(scope, msg));
            return Some(promise);
        }
    };

    let mod_type = match parse_import_attributes(scope, import_attributes, false, false) {
        Ok(t) => t,
        Err(e) => {
            let msg = v8_str(scope, e.message());
            let _ = resolver.reject(scope, v8::Exception::type_error(scope, msg));
            return Some(promise);
        }
    };

    let cached_mod = {
        let borrow = reg.borrow();
        borrow.realms.get(&realm_id).and_then(|realm| {
            realm
                .graph
                .get_handle(&resolved_url, mod_type)
                .map(|h| (resolved_url.clone(), h))
        })
    };

    // Enforce worker response CSP (`script-src-elem` or `connect-src` for JSON)
    // on dynamic import BEFORE returning cached modules or issuing network fetches.
    let dyn_csp_kind = if mod_type == RequestedModuleType::Json {
        "connect"
    } else {
        "script-elem"
    };
    let csp_allowed = {
        v8::scope!(let hs, scope);
        let main_ctx = Local::new(hs, &main_ctx_g);
        let mscope = &mut v8::ContextScope::new(hs, main_ctx);
        let owner_obj = Local::new(mscope, &owner_g);
        super::worker_csp::check_worker_csp_rust(mscope, owner_obj, dyn_csp_kind, &resolved_url)
    };
    if !csp_allowed {
        let msg = v8_str(
            scope,
            &format!(
                "Failed to fetch dynamically imported module '{resolved_url}': Refused to load script because it violates Content Security Policy."
            ),
        );
        let err = v8::Exception::type_error(scope, msg);
        let _ = resolver.reject(scope, err);
        return Some(promise);
    }

    if let Some((_, mod_g)) = cached_mod {
        let m = Local::new(scope, mod_g);
        match m.get_status() {
            v8::ModuleStatus::Evaluated => {
                let ns = m.get_module_namespace();
                let _ = resolver.resolve(scope, ns);
                return Some(promise);
            }
            v8::ModuleStatus::Errored => {
                let ex = m.get_exception();
                let _ = resolver.reject(scope, ex);
                return Some(promise);
            }
            _ => {}
        }
    }

    // Synchronously snapshot blob: URL bytes/MIME before async module graph load
    // so an immediate `URL.revokeObjectURL(url)` does not break `import(url)`.
    let blob_snap = if resolved_url.to_ascii_lowercase().starts_with("blob:") {
        let wg = scope.get_current_context().global(scope);
        snapshot_blob_url_sync(scope, wg, &resolved_url)
    } else {
        None
    };

    let resolver_id = {
        let mut borrow = reg.borrow_mut();
        let Some(realm) = borrow.realms.get_mut(&realm_id) else {
            return Some(promise);
        };
        realm.next_resolver_id += 1;
        let rid = realm.next_resolver_id;
        realm
            .pending_resolvers
            .insert(rid, v8::Global::new(scope, resolver));
        rid
    };

    {
        v8::scope!(let hs, scope);
        let main_ctx = Local::new(hs, main_ctx_g);
        let mscope = &mut v8::ContextScope::new(hs, main_ctx);
        let main_global = Local::new(mscope, main_global_g);
        let snap = blob_snap.or_else(|| {
            if resolved_url.to_ascii_lowercase().starts_with("blob:") {
                snapshot_blob_url_sync(mscope, main_global, &resolved_url)
            } else {
                None
            }
        });
        let graph_p = ensure_module_graph_opts(
            mscope,
            main_global,
            &reg,
            realm_id,
            &resolved_url,
            mod_type,
            true,
            snap,
        );
        if let Some(po) = graph_p.and_then(as_obj) {
            let dctx = v8::Array::new(mscope, 4);
            let r_num = v8::Number::new(mscope, realm_id as f64);
            let rid_num = v8::Number::new(mscope, resolver_id as f64);
            let url_v = v8_str(mscope, &resolved_url);
            let mt_v = v8::Integer::new(mscope, mod_type.to_code());
            dctx.set_index(mscope, 0, r_num.into());
            dctx.set_index(mscope, 1, rid_num.into());
            dctx.set_index(mscope, 2, url_v.into());
            dctx.set_index(mscope, 3, mt_v.into());
            let f_ok = mk_step_fn(mscope, cb_worker_mod_step, "", 1, 20, dctx.into());
            let f_er = mk_step_fn(mscope, cb_worker_mod_step, "", 1, 21, dctx.into());
            let _ = call_method(mscope, po, "then", &[f_ok.into(), f_er.into()]);
        }
    }
    Some(promise)
}

/// `Ok((module_id, [(specifier, type, resolved_url)]))` or `Err((exception, is_syntax))`.
type RegisterResult =
    Result<(usize, Vec<(String, RequestedModuleType, String)>), (v8::Global<v8::Value>, bool)>;

pub(crate) fn compile_and_register_module(
    scope: &mut v8::PinScope<'_, '_>,
    reg: &WorkerModuleSlot,
    realm_id: u64,
    req_url: &str,
    final_url: &str,
    mod_type: RequestedModuleType,
    code: &str,
) -> RegisterResult {
    let wctx_g = {
        let borrow = reg.borrow();
        let realm = borrow
            .realms
            .get(&realm_id)
            .ok_or_else(|| (make_global_type_err(scope, "Worker realm closed"), false))?;
        if let Some(idx) = realm
            .graph
            .get_index(final_url, mod_type)
            .or_else(|| realm.graph.get_index(req_url, mod_type))
        {
            let reqs = realm.graph.modules[idx].requests.clone();
            return Ok((idx, reqs));
        }
        realm.context.clone()
    };

    v8::scope!(let hs, scope);
    let wctx = Local::new(hs, wctx_g);
    let wscope = &mut v8::ContextScope::new(hs, wctx);

    if mod_type == RequestedModuleType::Json || mod_type == RequestedModuleType::Text {
        let stripped = code.strip_prefix('\u{FEFF}').unwrap_or(code);
        let export_val = if mod_type == RequestedModuleType::Json {
            v8::tc_scope!(let tc, wscope);
            let src_s = v8_str(tc, stripped);
            let parsed = v8::json::parse(tc, src_s);
            if tc.has_caught() || parsed.is_none() {
                let ex = tc.exception().unwrap_or_else(|| {
                    let m = v8_str(tc, "Invalid JSON module");
                    v8::Exception::syntax_error(tc, m)
                });
                tc.reset();
                return Err((v8::Global::new(tc, ex), true));
            }
            parsed.unwrap()
        } else {
            v8_str(wscope, stripped).into()
        };
        let mut borrow = reg.borrow_mut();
        let realm = borrow
            .realms
            .get_mut(&realm_id)
            .ok_or_else(|| (make_global_type_err(wscope, "Worker realm closed"), false))?;
        let idx = realm.graph.register_synthetic_module(
            wscope,
            req_url,
            final_url,
            mod_type,
            export_val,
            worker_json_eval_cb,
        );
        return Ok((idx, Vec::new()));
    }

    let mut borrow = reg.borrow_mut();
    let realm = borrow
        .realms
        .get_mut(&realm_id)
        .ok_or_else(|| (make_global_type_err(wscope, "Worker realm closed"), false))?;
    match realm
        .graph
        .compile_js_module(wscope, req_url, final_url, code, false, true)
    {
        Ok(res) => Ok(res),
        Err(ChildCompileError::Syntax { exception, message }) => {
            let ex_l = Local::new(wscope, &exception);
            let msg_l = message.map(|m| Local::new(wscope, m));
            stamp_err_loc(wscope, ex_l, msg_l, Some(final_url));
            Err((exception, true))
        }
        Err(ChildCompileError::ResolveOrAttr { exception }) => Err((exception, false)),
    }
}

fn make_global_type_err(scope: &mut v8::PinScope<'_, '_>, msg: &str) -> v8::Global<v8::Value> {
    let ms = v8_str(scope, msg);
    let err = v8::Exception::type_error(scope, ms);
    v8::Global::new(scope, err)
}

fn snapshot_blob_url_sync(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    blob_url: &str,
) -> Option<(Vec<u8>, Option<String>)> {
    let (caller_origin, caller_part) = super::worker_core::context_partition_key(scope, global);
    if let Some(e) = crate::worker_bridge::blob_registry_get_for_context(
        scope,
        blob_url,
        &caller_origin,
        &caller_part,
    ) {
        return Some((e.bytes.to_vec(), Some(e.mime)));
    }
    let bo = prop_obj(scope, global, "__blobObjs")
        .and_then(|m| get_prop(scope, m, blob_url))
        .and_then(as_obj)?;
    let mime = prop_str(scope, bo, "type");
    let bv = get_prop(scope, bo, "_bytes")?;
    let view = Local::<v8::ArrayBufferView>::try_from(bv).ok()?;
    let mut raw = vec![0u8; view.byte_length()];
    view.copy_contents(&mut raw);
    Some((raw, mime))
}

fn check_doc_worker_mod_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    csp_kind: &str,
    url: &str,
) -> bool {
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return true;
    };
    let kv = v8_str(scope, csp_kind);
    let uv = v8_str(scope, url);
    let emp = v8_str(scope, "");
    let allowed = call_method(
        scope,
        ops,
        "op_csp_allows_url",
        &[kv.into(), uv.into(), emp.into()],
    )
    .is_none_or(|v| v.boolean_value(scope));
    crate::webidl::security::csp_report::flush_csp_violations(scope, global);
    allowed
}

pub(crate) fn load_children_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    reg: &WorkerModuleSlot,
    realm_id: u64,
    requests: &[(String, RequestedModuleType, String)],
) -> Option<Local<'s, v8::Value>> {
    load_children_promise_opts(scope, global, reg, realm_id, requests, false)
}

pub(crate) fn load_children_promise_opts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    reg: &WorkerModuleSlot,
    realm_id: u64,
    requests: &[(String, RequestedModuleType, String)],
    is_dynamic: bool,
) -> Option<Local<'s, v8::Value>> {
    if requests.is_empty() {
        let u = v8::undefined(scope);
        return promise_resolve(scope, global, u.into());
    }
    let arr = v8::Array::new(scope, requests.len() as i32);
    for (i, (_, dep_type, dep_url)) in requests.iter().enumerate() {
        let dp = ensure_module_graph_opts(
            scope, global, reg, realm_id, dep_url, *dep_type, is_dynamic, None,
        )?;
        arr.set_index(scope, i as u32, dp);
    }
    let pc = prop_obj(scope, global, "Promise")?;
    call_method(scope, pc, "all", &[arr.into()])
}

#[allow(clippy::too_many_arguments)]
fn ensure_module_graph_opts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    reg: &WorkerModuleSlot,
    realm_id: u64,
    req_url: &str,
    mod_type: RequestedModuleType,
    is_dynamic: bool,
    blob_snap: Option<(Vec<u8>, Option<String>)>,
) -> Option<Local<'s, v8::Value>> {
    let (already_loaded, existing_in_flight, creds, root_url, ref_pol) = {
        let borrow = reg.borrow();
        let realm = borrow.realms.get(&realm_id)?;
        let loaded = realm.graph.contains_key(req_url, mod_type);
        let inf = realm
            .in_flight
            .get(&(req_url.to_string(), mod_type))
            .cloned();
        (
            loaded,
            inf,
            realm.credentials.clone(),
            realm.root_url.clone(),
            realm.referrer_policy.clone(),
        )
    };
    if already_loaded {
        let u = v8::undefined(scope);
        return promise_resolve(scope, global, u.into());
    }
    if let Some(p_g) = existing_in_flight {
        return Some(Local::new(scope, p_g).into());
    }

    let doc_csp_kind = if mod_type == RequestedModuleType::Json {
        "connect"
    } else {
        "worker"
    };
    let lower = req_url.to_ascii_lowercase();
    if lower.starts_with("data:") {
        if !is_dynamic && !check_doc_worker_mod_csp(scope, global, doc_csp_kind, req_url) {
            let msg = v8_str(
                scope,
                "Refused to load worker script because it violates Content Security Policy.",
            );
            return promise_reject(scope, global, v8::Exception::type_error(scope, msg));
        }
        let dmime = extract_data_url_mime(req_url);
        let mime_ok = match mod_type {
            RequestedModuleType::JavaScript => !dmime.is_empty() && is_worker_js_mime(&dmime),
            RequestedModuleType::Json => !dmime.is_empty() && is_json_mime(&dmime),
            RequestedModuleType::Css => false,
            RequestedModuleType::Text => true,
        };
        if !mime_ok {
            let msg = v8_str(
                scope,
                &format!("Failed to load module script: unsupported MIME type \"{dmime}\"."),
            );
            let err = v8::Exception::type_error(scope, msg);
            return promise_reject(scope, global, err);
        }
        let code = match decode_data_text_url_rust(req_url) {
            Ok(s) => s,
            Err(e) => {
                let msg = v8_str(scope, e);
                let err = v8::Exception::type_error(scope, msg);
                return promise_reject(scope, global, err);
            }
        };
        return match compile_and_register_module(
            scope, reg, realm_id, req_url, req_url, mod_type, &code,
        ) {
            Ok((_, reqs)) => {
                load_children_promise_opts(scope, global, reg, realm_id, &reqs, is_dynamic)
            }
            Err((ex_g, _)) => {
                let ex = Local::new(scope, ex_g);
                promise_reject(scope, global, ex)
            }
        };
    }

    if lower.starts_with("blob:") {
        if !is_dynamic && !check_doc_worker_mod_csp(scope, global, doc_csp_kind, req_url) {
            let msg = v8_str(
                scope,
                "Refused to load worker script because it violates Content Security Policy.",
            );
            return promise_reject(scope, global, v8::Exception::type_error(scope, msg));
        }
        let snap = blob_snap.or_else(|| snapshot_blob_url_sync(scope, global, req_url));
        let text_opt = snap.and_then(|(bytes, mime_opt)| {
            let mime_ok = match mod_type {
                RequestedModuleType::JavaScript => mime_opt
                    .as_deref()
                    .is_none_or(|t| t.trim().is_empty() || is_worker_js_mime(t)),
                RequestedModuleType::Json => mime_opt
                    .as_deref()
                    .is_some_and(|t| !t.trim().is_empty() && is_json_mime(t)),
                RequestedModuleType::Css => false,
                RequestedModuleType::Text => true,
            };
            mime_ok.then(|| diting_runtime::modules::decode_utf8_bom_only(&bytes))
        });
        let Some(code) = text_opt else {
            let msg = v8_str(
                scope,
                &format!("Failed to fetch dynamically imported module: {req_url}"),
            );
            let err = v8::Exception::type_error(scope, msg);
            return promise_reject(scope, global, err);
        };
        return match compile_and_register_module(
            scope, reg, realm_id, req_url, req_url, mod_type, &code,
        ) {
            Ok((_, reqs)) => {
                load_children_promise_opts(scope, global, reg, realm_id, &reqs, is_dynamic)
            }
            Err((ex_g, _)) => {
                let ex = Local::new(scope, ex_g);
                promise_reject(scope, global, ex)
            }
        };
    }

    if !lower.starts_with("http:") && !lower.starts_with("https:") {
        if !is_dynamic {
            let _ = check_doc_worker_mod_csp(scope, global, doc_csp_kind, req_url);
        }
        let msg = v8_str(
            scope,
            &format!("Failed to fetch module script: unsupported URL scheme \"{req_url}\"."),
        );
        let err = v8::Exception::type_error(scope, msg);
        return promise_reject(scope, global, err);
    }

    let uv = v8_str(scope, req_url);
    let fbox = v8::Array::new(scope, 5);
    let r_num = v8::Number::new(scope, realm_id as f64);
    let mt_v = v8::Integer::new(scope, mod_type.to_code());
    let dyn_b = v8::Boolean::new(scope, is_dynamic);
    fbox.set_index(scope, 0, r_num.into());
    fbox.set_index(scope, 1, uv.into());
    fbox.set_index(scope, 2, mt_v.into());
    fbox.set_index(scope, 3, uv.into());
    fbox.set_index(scope, 4, dyn_b.into());

    // Initial static module graph of a Dedicated/Shared Module Worker checks the
    // creator document's CSP (`worker-src` / `connect-src` for JSON) before the
    // initial request and before every redirect hop via `op_csp_fetch_url`.
    if !is_dynamic {
        if let Some(ops) = crate::webidl::core::v8_util::ops_obj(scope, global) {
            if get_prop(scope, ops, "op_csp_fetch_url").is_some_and(|v| v.is_function()) {
                // HTML §10.2.5: initial static module graph fetches use the outside
                // settings object's origin (even when the root script is a `data:` URL;
                // opaque `"null"` applies to dynamic `import()` inside the worker).
                let page_origin = prop_obj(scope, global, "location")
                    .and_then(|l| get_prop(scope, l, "href"))
                    .filter(|v| v.is_string())
                    .and_then(|v| url::Url::parse(&v.to_rust_string_lossy(scope)).ok())
                    .filter(|u| matches!(u.scheme(), "http" | "https"))
                    .map(|u| u.origin().ascii_serialization())
                    .unwrap_or_else(|| "null".to_string());
                let hdrs = v8::Object::new(scope);
                match mod_type {
                    RequestedModuleType::Json => {
                        set_prop_str(scope, hdrs, "Accept", "application/json,*/*;q=0.5");
                    }
                    RequestedModuleType::Text => {
                        set_prop_str(scope, hdrs, "Accept", "text/plain,*/*;q=0.5");
                    }
                    _ => {}
                }
                let ref_pack = format!("{ref_pol}\0{root_url}");
                let ck = v8_str(scope, doc_csp_kind);
                let cr = v8_str(scope, &creds);
                let og = v8_str(scope, &page_origin);
                let rp = v8_str(scope, &ref_pack);
                if let Some(fp) = call_method(
                    scope,
                    ops,
                    "op_csp_fetch_url",
                    &[
                        uv.into(),
                        ck.into(),
                        cr.into(),
                        hdrs.into(),
                        og.into(),
                        rp.into(),
                    ],
                )
                .and_then(as_obj)
                {
                    let f_ok = mk_step_fn(scope, cb_worker_mod_step, "", 1, 4, fbox.into());
                    let f_clean = mk_step_fn(scope, cb_worker_mod_step, "", 1, 3, fbox.into());
                    let p = call_method(scope, fp, "then", &[f_ok.into(), f_clean.into()])?;
                    if let Ok(p_prom) = Local::<v8::Promise>::try_from(p) {
                        let mut borrow = reg.borrow_mut();
                        if let Some(realm) = borrow.realms.get_mut(&realm_id) {
                            realm.in_flight.insert(
                                (req_url.to_string(), mod_type),
                                v8::Global::new(scope, p_prom),
                            );
                        }
                    }
                    return Some(p);
                }
            }
        }
    }

    // Async HTTP(S) fetch with CORS mode, worker credentials, Referrer-Policy,
    // and opaque-origin enforcement for dynamic imports from data: workers.
    let init = v8::Object::new(scope);
    let cors_s = v8_str(scope, "cors");
    let creds_s = v8_str(scope, &creds);
    set_prop(scope, init, "mode", cors_s.into());
    set_prop(scope, init, "credentials", creds_s.into());
    crate::webidl::core::v8_util::set_priv_bool(
        scope,
        init,
        crate::webidl::core::v8_util::PRIV_FETCH_SKIP_DOC_CSP,
        true,
    );
    let rfv = v8_str(scope, &root_url);
    set_prop(scope, init, "referrer", rfv.into());
    if !ref_pol.is_empty() {
        let rpv = v8_str(scope, &ref_pol);
        set_prop(scope, init, "referrerPolicy", rpv.into());
    }
    if is_dynamic && root_url.to_ascii_lowercase().starts_with("data:") {
        crate::webidl::core::v8_util::set_priv_bool(
            scope,
            init,
            crate::webidl::core::v8_util::PRIV_FETCH_WORKER_OPAQUE,
            true,
        );
    }
    let accept_val = match mod_type {
        RequestedModuleType::Json => Some("application/json,*/*;q=0.5"),
        RequestedModuleType::Text => Some("text/plain,*/*;q=0.5"),
        _ => None,
    };
    if let Some(av) = accept_val {
        let hdrs = v8::Object::new(scope);
        set_prop_str(scope, hdrs, "Accept", av);
        set_prop(scope, init, "headers", hdrs.into());
    }
    let fp = call_global(scope, global, "fetch", &[uv.into(), init.into()]).and_then(as_obj)?;

    let f_chk = mk_step_fn(scope, cb_worker_mod_step, "", 1, 1, fbox.into());
    let f_comp = mk_step_fn(scope, cb_worker_mod_step, "", 1, 2, fbox.into());
    let f_clean = mk_step_fn(scope, cb_worker_mod_step, "", 1, 3, fbox.into());
    let p1 = call_method(scope, fp, "then", &[f_chk.into(), f_clean.into()]).and_then(as_obj)?;
    let p2 = call_method(scope, p1, "then", &[f_comp.into()])?;
    if let Ok(p2_prom) = Local::<v8::Promise>::try_from(p2) {
        let mut borrow = reg.borrow_mut();
        if let Some(realm) = borrow.realms.get_mut(&realm_id) {
            realm.in_flight.insert(
                (req_url.to_string(), mod_type),
                v8::Global::new(scope, p2_prom),
            );
        }
    }
    Some(p2)
}

pub(crate) fn remap_error_to_current_realm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    err: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Some(obj) = as_obj(err) else {
        return err;
    };
    let name = get_prop(scope, obj, "name")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let msg = get_prop(scope, obj, "message")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let msg_v = v8_str(scope, &msg);
    match name.as_str() {
        "TypeError" => v8::Exception::type_error(scope, msg_v),
        "RangeError" => v8::Exception::range_error(scope, msg_v),
        "SyntaxError" => v8::Exception::syntax_error(scope, msg_v),
        "ReferenceError" => v8::Exception::reference_error(scope, msg_v),
        "Error" => v8::Exception::error(scope, msg_v),
        // Preserve DOMException and custom user errors as-is.
        _ => err,
    }
}

webidl_cb!(fn cb_bare_worker_fetch_rethrow(scope, args) {
    let mapped = remap_error_to_current_realm(scope, args.get(0));
    scope.throw_exception(mapped);
});

webidl_cb!(fn cb_bare_worker_fetch(scope, global, args, mut rv) -> Option<()> {
    let orig = as_fn(args.data())?;
    let argc = args.length().max(0) as usize;
    let mut fwd = Vec::with_capacity(argc);
    for i in 0..argc {
        fwd.push(args.get(i as i32));
    }
    let prom_ctor = prop_obj(scope, global, "Promise");
    let ret = {
        v8::tc_scope!(let tc, scope);
        let r = orig.call(tc, args.this().into(), &fwd);
        if tc.has_caught() {
            let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            let mapped = remap_error_to_current_realm(tc, ex);
            if let Some(pc) = prom_ctor {
                if let Some(rej) = call_method(tc, pc, "reject", &[mapped]) {
                    rv.set(rej);
                    return None;
                }
            }
            tc.throw_exception(mapped);
            return None;
        }
        r
    };
    let val = ret.unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(pc) = prom_ctor {
        if let Some(w_prom) = call_method(scope, pc, "resolve", &[val]).and_then(as_obj) {
            if let Some(on_err) =
                make_native_fn(scope, cb_bare_worker_fetch_rethrow, "", 1, None)
            {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                if let Some(chained) = call_method(scope, w_prom, "then", &[undef, on_err.into()]) {
                    rv.set(chained);
                    return None;
                }
            }
            rv.set(w_prom.into());
            return None;
        }
    }
    rv.set(val);
});

pub(crate) fn populate_bare_worker_context(
    scope: &mut v8::PinScope<'_, '_>,
    main_ctx: Local<'_, v8::Context>,
    wself_raw: Local<'_, v8::Object>,
    install_module_import_scripts: bool,
) -> Option<(v8::Global<v8::Context>, v8::Global<v8::Object>)> {
    // Use the bare ECMAScript-only snapshot context so worker realms never
    // inherit main-window DOM globals and still route `eval`/`Function` through
    // the CSP / Trusted Types codegen gate.
    let wctx = crate::webidl::core::v8_util::new_bare_child_context(scope, main_ctx);
    let proto_opt = wself_raw.get_prototype(scope);
    let crypto_priv =
        crate::webidl::core::v8_util::priv_get(scope, wself_raw, b"diting#wgs_crypto");
    let idb_priv =
        crate::webidl::core::v8_util::priv_get(scope, wself_raw, b"diting#wgs_indexeddb");
    let perf_priv =
        crate::webidl::core::v8_util::priv_get(scope, wself_raw, b"diting#wgs_performance");
    let csp_chk_priv =
        crate::webidl::core::v8_util::priv_get(scope, wself_raw, b"diting#g:checkWorkerCsp");
    let sw_csp_meta_priv =
        crate::webidl::core::v8_util::priv_get(scope, wself_raw, b"diting#swCspMeta");
    let part_key_priv =
        crate::webidl::core::v8_util::priv_get(scope, wself_raw, b"diting:worker_part_key");
    let wloc_state_priv = prop_obj(scope, wself_raw, "location")
        .and_then(|o| crate::webidl::core::v8_util::priv_get_obj(scope, o, b"diting#wloc"));
    let wnav_state_priv = prop_obj(scope, wself_raw, "navigator")
        .and_then(|o| crate::webidl::core::v8_util::priv_get_obj(scope, o, b"diting#wnav"));
    let keys_args = v8::GetPropertyNamesArgsBuilder::new()
        .mode(v8::KeyCollectionMode::OwnOnly)
        .property_filter(v8::PropertyFilter::ALL_PROPERTIES)
        .build();
    let own_keys = wself_raw.get_own_property_names(scope, keys_args);
    let mut pairs: Vec<(String, Local<v8::Value>, bool)> = Vec::new();
    let mut on_handlers: Vec<(&'static str, Local<v8::Value>)> = Vec::new();
    if let Some(keys) = own_keys {
        for i in 0..keys.length() {
            let Some(k) = keys.get_index(scope, i) else {
                continue;
            };
            if !k.is_string() {
                continue;
            }
            let ks = k.to_rust_string_lossy(scope);
            if crate::webidl::finalize::finalize_sweeps::is_ecmascript_intrinsic_global(&ks)
                || REALM_INTRINSICS.contains(&ks.as_str())
                || matches!(
                    ks.as_str(),
                    "window" | "document" | "top" | "parent" | "frames"
                )
            {
                continue;
            }
            let dont_enum = wself_raw
                .get_property_attributes(scope, k)
                .is_some_and(|a| a.is_dont_enum());
            if let Some(v) = wself_raw.get(scope, k) {
                match ks.as_str() {
                    "onconnect" => on_handlers.push(("onconnect", v)),
                    "onmessage" => on_handlers.push(("onmessage", v)),
                    "onmessageerror" => on_handlers.push(("onmessageerror", v)),
                    "onerror" => on_handlers.push(("onerror", v)),
                    _ => pairs.push((ks, v, dont_enum)),
                }
            }
        }
    }

    let main_global = main_ctx.global(scope);
    let ops_val = crate::webidl::core::v8_util::ops_obj(scope, main_global);
    let wctx_g = v8::Global::new(scope, wctx);
    let wglobal_g = {
        v8::scope!(let hs, scope);
        let wctx_l = Local::new(hs, &wctx_g);
        let wscope = &mut v8::ContextScope::new(hs, wctx_l);
        let wg = wctx_l.global(wscope);
        if let Some(ops_v) = ops_val {
            crate::webidl::core::v8_util::priv_set(
                wscope,
                wg,
                crate::webidl::core::v8_util::PRIV_OPS,
                ops_v.into(),
            );
        }
        if let Some(proto) = proto_opt {
            let _ = wg.set_prototype(wscope, proto);
        }
        if let Some(c) = crypto_priv {
            crate::webidl::core::v8_util::priv_set(wscope, wg, b"diting#wgs_crypto", c);
        }
        if let Some(idb) = idb_priv {
            crate::webidl::core::v8_util::priv_set(wscope, wg, b"diting#wgs_indexeddb", idb);
        }
        if let Some(p) = perf_priv {
            crate::webidl::core::v8_util::priv_set(wscope, wg, b"diting#wgs_performance", p);
        }
        if let Some(chk) = csp_chk_priv {
            crate::webidl::core::v8_util::priv_set(wscope, wg, b"diting#g:checkWorkerCsp", chk);
        }
        if let Some(meta) = sw_csp_meta_priv {
            crate::webidl::core::v8_util::priv_set(wscope, wg, b"diting#swCspMeta", meta);
        }
        if let Some(pk) = part_key_priv {
            crate::webidl::core::v8_util::priv_set(wscope, wg, b"diting:worker_part_key", pk);
        }
        for (ks, val, dont_enum) in pairs {
            if dont_enum {
                let k = v8_str(wscope, &ks);
                let _ =
                    wg.define_own_property(wscope, k.into(), val, v8::PropertyAttribute::DONT_ENUM);
            } else {
                set_prop(wscope, wg, &ks, val);
            }
        }
        if wloc_state_priv.is_some() || wnav_state_priv.is_some() {
            if let (Some((wloc_c, wloc_p)), Some((wnav_c, wnav_p))) = (
                super::worker_scope::build_worker_iface_ctor(wscope, "WorkerLocation", None, None),
                super::worker_scope::build_worker_iface_ctor(wscope, "WorkerNavigator", None, None),
            ) {
                super::worker_classic::install_worker_nav_loc_protos(wscope, wnav_p, wloc_p);
                set_prop(wscope, wg, "WorkerLocation", wloc_c.into());
                set_prop(wscope, wg, "WorkerNavigator", wnav_c.into());
                if let Some(st) = wloc_state_priv {
                    let wloc = v8::Object::new(wscope);
                    let _ = wloc.set_prototype(wscope, wloc_p.into());
                    super::worker_classic::stamp_worker_priv_state(wscope, wloc, "diting#wloc", st);
                    set_prop(wscope, wg, "location", wloc.into());
                }
                if let Some(st) = wnav_state_priv {
                    let wnav = v8::Object::new(wscope);
                    let _ = wnav.set_prototype(wscope, wnav_p.into());
                    super::worker_classic::stamp_worker_priv_state(wscope, wnav, "diting#wnav", st);
                    set_prop(wscope, wg, "navigator", wnav.into());
                }
            }
        }
        for (hname, init_val) in on_handlers {
            let (get_op, set_op, priv_tag) = match hname {
                "onconnect" => (44, 45, "diting#wgs_onconnect"),
                "onmessage" => (46, 47, "diting#wgs_onmessage"),
                "onmessageerror" => (48, 49, "diting#wgs_onmessageerror"),
                _ => (50, 51, "diting#wgs_onerror"),
            };
            let stored: Local<v8::Value> = if init_val.is_object() {
                init_val
            } else {
                v8::null(wscope).into()
            };
            let pk = crate::webidl::core::v8_util::priv_key(wscope, priv_tag);
            let _ = wg.set_private(wscope, pk, stored);
            let dg = v8::Integer::new(wscope, get_op);
            let ds = v8::Integer::new(wscope, set_op);
            let gname = format!("get {hname}");
            let sname = format!("set {hname}");
            if let (Some(gf), Some(sf)) = (
                make_native_fn(
                    wscope,
                    super::worker_classic::cb_worker_proto_get,
                    &gname,
                    0,
                    Some(dg.into()),
                ),
                make_native_fn(
                    wscope,
                    super::worker_classic::cb_worker_proto_get,
                    &sname,
                    1,
                    Some(ds.into()),
                ),
            ) {
                let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
                desc.set_enumerable(true);
                desc.set_configurable(true);
                let hk = v8_str(wscope, hname);
                let _ = wg.define_property(wscope, hk.into(), &desc);
            }
        }
        if install_module_import_scripts {
            // Replace module `importScripts` with a function created inside `wctx` so its
            // thrown TypeError is an instance of the worker realm's own `TypeError`.
            let flag = v8::Boolean::new(wscope, false);
            if let Some(imp_fn) = make_native_fn(
                wscope,
                super::worker_scope::cb_import_scripts_call,
                "importScripts",
                0,
                Some(flag.into()),
            ) {
                set_prop(wscope, wg, "importScripts", imp_fn.into());
            }
        }
        // Wrap `fetch` inside `wctx` so rejections/throws carry the bare worker
        // realm's own `TypeError`/`Error` intrinsics instead of the parent realm's.
        if let Some(orig_fetch) = crate::webidl::core::v8_util::prop_fn(wscope, wg, "fetch") {
            if let Some(wrapped_fetch) = make_native_fn(
                wscope,
                cb_bare_worker_fetch,
                "fetch",
                1,
                Some(orig_fetch.into()),
            ) {
                set_prop(wscope, wg, "fetch", wrapped_fetch.into());
            }
        }
        super::worker_net_hooks::localize_bare_worker_xhr_ifaces(wscope, wg);
        // Wrap `Function` / `AsyncFunction` / `GeneratorFunction` /
        // `AsyncGeneratorFunction` inside `wctx` so `new Function(trustedScript)`
        // unwraps TrustedScript arguments and flags `is_trusted_function_args`
        // for V8's CSP / Trusted Types codegen callback.
        diting_runtime::vm::with_internal_codegen_allowed(wscope, |s| {
            crate::webidl::security::trusted_types_sinks::wrap_function_ctor_family_in_context(
                s, wg, false,
            );
        });
        define_readonly_self(wscope, wg, wg);
        // A worker realm has no `window` / `document` / frame tree; make sure no
        // main-thread alias leaked in through the context's own bootstrap.
        for hidden in ["window", "document", "top", "parent", "frames"] {
            let hk = v8_str(wscope, hidden);
            let _ = wg.delete(wscope, hk.into());
        }
        v8::Global::new(wscope, wg)
    };
    Some((wctx_g, wglobal_g))
}

/// Entry point for booting a Dedicated or Shared Module Worker using real V8 ESM.
#[allow(clippy::too_many_arguments)]
pub(crate) fn start_worker_module<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    kind: WorkerModKind,
    slot: i32,
    owner: Local<'s, v8::Object>,
    shim: Local<'s, v8::Object>,
    wself_raw: Local<'s, v8::Object>,
    mod_url: &str,
    code: &str,
) {
    let reg = ensure_registry(scope);
    let main_ctx = scope.get_current_context();
    let creds = get_prop(scope, owner, "_credentials")
        .filter(|v| v.is_string())
        .or_else(|| get_prop(scope, owner, "credentials").filter(|v| v.is_string()))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "same-origin".to_string());
    let ref_pol = prop_str(scope, owner, "_respReferrerPolicy").unwrap_or_default();

    let realm_id = {
        let mut borrow = reg.borrow_mut();
        borrow.next_id += 1;
        borrow.next_id
    };

    let Some((wctx_g, wg_g)) = populate_bare_worker_context(scope, main_ctx, wself_raw, true)
    else {
        fire_bootstrap_fail(scope, global, kind, owner);
        return;
    };
    let wglobal = Local::new(scope, &wg_g);

    // Point the worker/SharedWorker state at the real isolated `wctx.global`!
    define_readonly_self(scope, wself_raw, wglobal);
    set_prop(scope, shim, "_workerRaw", wglobal.into());
    set_prop(scope, shim, "_workerSelf", wglobal.into());
    if kind == WorkerModKind::Shared {
        set_prop(scope, owner, "scope", wglobal.into());
        set_prop(scope, owner, "wself", wglobal.into());
    }

    {
        let mut borrow = reg.borrow_mut();
        borrow.by_global.insert(wg_g, realm_id);
        borrow.realms.insert(
            realm_id,
            WorkerModuleRealm {
                context: wctx_g,
                main_context: v8::Global::new(scope, main_ctx),
                main_global: v8::Global::new(scope, global),
                owner: v8::Global::new(scope, owner),
                root_url: mod_url.to_string(),
                credentials: creds,
                referrer_policy: ref_pol,
                graph: ChildModuleGraph::default(),
                in_flight: HashMap::new(),
                pending_resolvers: HashMap::new(),
                next_resolver_id: 0,
            },
        );
    }

    let (_, root_reqs) = match compile_and_register_module(
        scope,
        &reg,
        realm_id,
        mod_url,
        mod_url,
        RequestedModuleType::JavaScript,
        code,
    ) {
        Ok(res) => res,
        Err((ex_g, _)) => {
            let ex = Local::new(scope, ex_g);
            log_console_error(scope, global, ex);
            fire_bootstrap_fail(scope, global, kind, owner);
            return;
        }
    };

    let Some(deps_p) =
        load_children_promise(scope, global, &reg, realm_id, &root_reqs).and_then(as_obj)
    else {
        fire_bootstrap_fail(scope, global, kind, owner);
        return;
    };

    let bctx = v8::Array::new(scope, 5);
    let r_num = v8::Number::new(scope, realm_id as f64);
    let k_num = v8::Integer::new(scope, if kind == WorkerModKind::Shared { 1 } else { 0 });
    let s_num = v8::Integer::new(scope, slot);
    let u_str = v8_str(scope, mod_url);
    bctx.set_index(scope, 0, r_num.into());
    bctx.set_index(scope, 1, k_num.into());
    bctx.set_index(scope, 2, s_num.into());
    bctx.set_index(scope, 3, owner.into());
    bctx.set_index(scope, 4, u_str.into());

    let f_ready = mk_step_fn(scope, cb_worker_mod_step, "", 1, 10, bctx.into());
    let f_fail = mk_step_fn(scope, cb_worker_mod_step, "", 1, 11, bctx.into());
    let _ = call_method(scope, deps_p, "then", &[f_ready.into(), f_fail.into()]);
}

/// Create and register a real isolated bare child `v8::Context` for a classic
/// `SharedWorker` (or fallback in-process classic `Worker`).
pub(crate) fn register_worker_classic_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    kind: WorkerModKind,
    owner: Local<'s, v8::Object>,
    shim: Local<'s, v8::Object>,
    wself_raw: Local<'s, v8::Object>,
    script_url: &str,
) -> Option<Local<'s, v8::Object>> {
    let reg = ensure_registry(scope);
    let main_ctx = scope.get_current_context();
    // HTML §10.2.6.4: classic workers always use `"same-origin"` credentials
    // for dynamic `import()` regardless of the SharedWorker `credentials` option.
    let creds = "same-origin".to_string();
    let ref_pol = prop_str(scope, owner, "_respReferrerPolicy").unwrap_or_default();

    let realm_id = {
        let mut borrow = reg.borrow_mut();
        borrow.next_id += 1;
        borrow.next_id
    };

    let (wctx_g, wg_g) = populate_bare_worker_context(scope, main_ctx, wself_raw, false)?;
    let wglobal = Local::new(scope, &wg_g);

    define_readonly_self(scope, wself_raw, wglobal);
    set_prop(scope, shim, "_workerRaw", wglobal.into());
    set_prop(scope, shim, "_workerSelf", wglobal.into());
    if kind == WorkerModKind::Shared {
        set_prop(scope, owner, "scope", wglobal.into());
        set_prop(scope, owner, "wself", wglobal.into());
    }

    {
        let mut borrow = reg.borrow_mut();
        borrow.by_global.insert(wg_g, realm_id);
        borrow.realms.insert(
            realm_id,
            WorkerModuleRealm {
                context: wctx_g,
                main_context: v8::Global::new(scope, main_ctx),
                main_global: v8::Global::new(scope, global),
                owner: v8::Global::new(scope, owner),
                root_url: script_url.to_string(),
                credentials: creds,
                referrer_policy: ref_pol,
                graph: ChildModuleGraph::default(),
                in_flight: HashMap::new(),
                pending_resolvers: HashMap::new(),
                next_resolver_id: 0,
            },
        );
    }

    Some(wglobal)
}
