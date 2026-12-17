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

use crate::modules::RequestedModuleType;

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::finalize_window::make_native_fn;
use super::script_prep_d1l::decode_data_text_url_rust;
use super::worker_classic_d1m::{define_readonly_self, extract_data_url_mime, stamp_err_loc};
use super::worker_d1m::{
    call_method, log_console_error, mk_step_fn, promise_reject, promise_resolve,
};
use super::worker_module_d1m::is_worker_js_mime;
use super::worker_module_eval_d1m::{cb_worker_mod_step, fire_bootstrap_fail};

/// JS built-in intrinsics that must come from the worker's own `v8::Context`
/// rather than being copied from the parent Window context.
const REALM_INTRINSICS: &[&str] = &[
    "Object",
    "Array",
    "Function",
    "eval",
    "Promise",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "Symbol",
    "Reflect",
    "Proxy",
    "JSON",
    "Math",
    "Date",
    "RegExp",
    "Error",
    "TypeError",
    "RangeError",
    "SyntaxError",
    "ReferenceError",
    "URIError",
    "EvalError",
    "Uint8Array",
    "Uint8ClampedArray",
    "Uint16Array",
    "Uint32Array",
    "Int8Array",
    "Int16Array",
    "Int32Array",
    "Float16Array",
    "Float32Array",
    "Float64Array",
    "BigInt64Array",
    "BigUint64Array",
    "ArrayBuffer",
    "DataView",
    "WebAssembly",
    "Intl",
    "self",
    "globalThis",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkerModKind {
    Dedicated,
    Shared,
}

pub(super) struct WorkerModEntry {
    pub(super) handle: v8::Global<v8::Module>,
    pub(super) url: String,
    pub(super) requests: Vec<(String, RequestedModuleType, String)>,
    pub(super) json_value: Option<v8::Global<v8::Value>>,
}

pub(super) struct WorkerModuleRealm {
    pub(super) context: v8::Global<v8::Context>,
    pub(super) main_context: v8::Global<v8::Context>,
    pub(super) main_global: v8::Global<v8::Object>,
    pub(super) owner: v8::Global<v8::Object>,
    pub(super) root_url: String,
    pub(super) credentials: String,
    pub(super) referrer_policy: String,
    pub(super) modules: Vec<WorkerModEntry>,
    pub(super) by_key: HashMap<(String, RequestedModuleType), usize>,
    pub(super) by_handle: HashMap<v8::Global<v8::Module>, usize>,
    pub(super) in_flight: HashMap<(String, RequestedModuleType), v8::Global<v8::Promise>>,
    pub(super) pending_resolvers: HashMap<u64, v8::Global<v8::PromiseResolver>>,
    pub(super) next_resolver_id: u64,
}

#[derive(Default)]
pub(crate) struct WorkerModuleRegistry {
    next_id: u64,
    pub(super) realms: HashMap<u64, WorkerModuleRealm>,
    pub(super) by_global: HashMap<v8::Global<v8::Object>, u64>,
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

pub(crate) type WorkerModuleSlot = Rc<RefCell<WorkerModuleRegistry>>;

fn ensure_registry(scope: &mut v8::PinScope<'_, '_>) -> WorkerModuleSlot {
    if let Some(realm) = crate::vm::realm_slots_from_scope(scope) {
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

pub(super) fn registry_from_scope(scope: &v8::PinScope<'_, '_>) -> Option<WorkerModuleSlot> {
    if let Some(realm) = crate::vm::realm_slots_from_scope(scope) {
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

pub(super) fn realm_id_for_global(
    scope: &mut v8::PinScope<'_, '_>,
    wself_raw: Local<'_, v8::Object>,
) -> Option<u64> {
    let reg = registry_from_scope(scope)?;
    let obj_g = v8::Global::new(scope, wself_raw);
    let borrow = reg.borrow();
    borrow.by_global.get(&obj_g).copied()
}

pub(super) fn is_json_mime(raw: &str) -> bool {
    crate::modules::is_valid_json_mime(raw)
}

/// WHATWG HTML §8.1.6.1 "resolve a module specifier" (without import maps).
pub(super) fn resolve_module_specifier(specifier: &str, referrer: &str) -> Result<String, String> {
    if specifier.is_empty() {
        return Err("Relative references must start with either \"/\", \"./\", or \"../\".".into());
    }
    if let Ok(abs) = url::Url::parse(specifier) {
        return Ok(abs.to_string());
    }
    let is_rel = specifier.starts_with('/')
        || specifier.starts_with("./")
        || specifier.starts_with("../")
        || specifier == "."
        || specifier == "..";
    if !is_rel {
        return Err(format!(
            "Failed to resolve module specifier \"{specifier}\". Relative references must start with either \"/\", \"./\", or \"../\"."
        ));
    }
    let base = url::Url::parse(referrer)
        .map_err(|_| format!("Invalid referrer URL \"{referrer}\" for \"{specifier}\"."))?;
    if base.cannot_be_a_base() {
        return Err(format!(
            "Failed to resolve relative module specifier \"{specifier}\" against opaque-path base \"{referrer}\"."
        ));
    }
    base.join(specifier)
        .map(|u| u.to_string())
        .map_err(|_| format!("Failed to resolve module specifier \"{specifier}\"."))
}

/// Fetch spec fragment preservation on redirect:
/// if the response URL has a fragment, keep it; otherwise inherit the request URL's fragment.
pub(super) fn apply_redirect_fragment(req_url: &str, resp_url: &str) -> String {
    let effective_resp = if resp_url.is_empty() {
        req_url
    } else {
        resp_url
    };
    if effective_resp.contains('#') {
        return effective_resp.to_string();
    }
    if let Some(hash_idx) = req_url.find('#') {
        return format!("{effective_resp}{}", &req_url[hash_idx..]);
    }
    effective_resp.to_string()
}

fn parse_worker_import_attrs(
    scope: &v8::PinScope<'_, '_>,
    attrs: Local<'_, v8::FixedArray>,
    has_positions: bool,
) -> Result<RequestedModuleType, String> {
    let stride = if has_positions { 3 } else { 2 };
    let len = attrs.length();
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i + 1 < len {
        let Some(k_data) = attrs.get(scope, i) else {
            break;
        };
        let Some(v_data) = attrs.get(scope, i + 1) else {
            break;
        };
        let Ok(k_str) = Local::<v8::String>::try_from(k_data) else {
            i += stride;
            continue;
        };
        let Ok(v_str) = Local::<v8::String>::try_from(v_data) else {
            i += stride;
            continue;
        };
        pairs.push((
            k_str.to_rust_string_lossy(scope),
            v_str.to_rust_string_lossy(scope),
        ));
        i += stride;
    }
    for (key, _) in &pairs {
        if key != "type" {
            return Err(format!("Import attribute \"{key}\" is not supported"));
        }
    }
    let mut mod_type = RequestedModuleType::JavaScript;
    for (_, val) in pairs {
        mod_type = match val.as_str() {
            "json" => RequestedModuleType::Json,
            "text" => RequestedModuleType::Text,
            other => return Err(format!("\"{other}\" is not a valid module type")),
        };
    }
    Ok(mod_type)
}

fn mod_type_code(mt: RequestedModuleType) -> i32 {
    match mt {
        RequestedModuleType::JavaScript => 0,
        RequestedModuleType::Json => 1,
        RequestedModuleType::Css => 2,
        RequestedModuleType::Text => 3,
    }
}

pub(super) fn mod_type_from_code(c: i32) -> RequestedModuleType {
    match c {
        1 => RequestedModuleType::Json,
        2 => RequestedModuleType::Css,
        3 => RequestedModuleType::Text,
        _ => RequestedModuleType::JavaScript,
    }
}

fn worker_json_eval_cb<'s>(
    context: Local<'s, v8::Context>,
    module: Local<'s, v8::Module>,
) -> Option<Local<'s, v8::Value>> {
    v8::callback_scope!(unsafe scope, context);
    let realm_id = realm_id_for_context(scope, context)?;
    let reg = registry_from_scope(scope)?;
    let mod_g = v8::Global::new(scope, module);
    let json_val_g = {
        let borrow = reg.borrow();
        let realm = borrow.realms.get(&realm_id)?;
        let &idx = realm.by_handle.get(&mod_g)?;
        realm.modules.get(idx)?.json_value.clone()
    };
    let val: Local<v8::Value> = json_val_g
        .map(|g| Local::new(scope, g))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let def_k = v8_str(scope, "default");
    let _ = module.set_synthetic_module_export(scope, def_k, val);
    let resolver = v8::PromiseResolver::new(scope)?;
    let undef = v8::undefined(scope);
    let _ = resolver.resolve(scope, undef.into());
    Some(resolver.get_promise(scope).into())
}

pub(super) fn worker_module_resolve_callback<'s>(
    context: Local<'s, v8::Context>,
    specifier: Local<'s, v8::String>,
    import_attributes: Local<'s, v8::FixedArray>,
    referrer: Local<'s, v8::Module>,
) -> Option<Local<'s, v8::Module>> {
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
    let req_type = parse_worker_import_attrs(scope, import_attributes, true)
        .unwrap_or(RequestedModuleType::JavaScript);
    let ref_g = v8::Global::new(scope, referrer);
    let target_g = {
        let borrow = reg.borrow();
        let realm = borrow.realms.get(&realm_id)?;
        let &ref_idx = realm.by_handle.get(&ref_g)?;
        let entry = realm.modules.get(ref_idx)?;
        let (_, _, resolved) = entry
            .requests
            .iter()
            .find(|(s, mt, _)| s == &spec_s && *mt == req_type)?;
        let &dep_idx = realm.by_key.get(&(resolved.clone(), req_type))?;
        Some(realm.modules.get(dep_idx)?.handle.clone())
    };
    match target_g {
        Some(h) => Some(Local::new(scope, h)),
        None => {
            let msg = v8_str(scope, &format!("Cannot resolve module \"{spec_s}\""));
            scope.throw_exception(v8::Exception::type_error(scope, msg));
            None
        }
    }
}

fn worker_import_meta_resolve_cb(
    scope: &mut v8::PinScope<'_, '_>,
    args: FunctionCallbackArguments<'_>,
    mut rv: ReturnValue,
) {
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
    match resolve_module_specifier(&spec, &base) {
        Ok(u) => rv.set(v8_str(scope, &u).into()),
        Err(e) => {
            let msg = v8_str(scope, &e);
            scope.throw_exception(v8::Exception::type_error(scope, msg));
        }
    }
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
        borrow.realms.get(&realm_id).and_then(|realm| {
            realm
                .by_handle
                .get(&mod_g)
                .and_then(|&idx| realm.modules.get(idx))
                .map(|e| e.url.clone())
        })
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
    resource_name: Local<'s, v8::Value>,
    specifier: Local<'s, v8::String>,
    import_attributes: Local<'s, v8::FixedArray>,
) -> Option<Local<'s, v8::Promise>> {
    let realm_id = current_worker_realm_id(scope)?;
    let reg = registry_from_scope(scope)?;
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope);

    let spec_s = specifier.to_rust_string_lossy(scope);
    let res_name_s = resource_name
        .is_string()
        .then(|| resource_name.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s != "<anonymous>" && s != "undefined");

    let (resolved_res, main_ctx_g, main_global_g, owner_g) = {
        let borrow = reg.borrow();
        let Some(realm) = borrow.realms.get(&realm_id) else {
            let msg = v8_str(scope, "Worker module realm no longer exists");
            let _ = resolver.reject(scope, v8::Exception::type_error(scope, msg));
            return Some(promise);
        };
        let referrer = res_name_s.unwrap_or_else(|| realm.root_url.clone());
        let resolved_res = resolve_module_specifier(&spec_s, &referrer);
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

    let mod_type = match parse_worker_import_attrs(scope, import_attributes, false) {
        Ok(t) => t,
        Err(e) => {
            let msg = v8_str(scope, &e);
            let _ = resolver.reject(scope, v8::Exception::type_error(scope, msg));
            return Some(promise);
        }
    };

    let cached_mod = {
        let borrow = reg.borrow();
        borrow.realms.get(&realm_id).and_then(|realm| {
            realm
                .by_key
                .get(&(resolved_url.clone(), mod_type))
                .and_then(|&idx| realm.modules.get(idx))
                .map(|e| (resolved_url.clone(), e.handle.clone()))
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
        super::worker_csp_d1m::check_worker_csp_rust(mscope, owner_obj, dyn_csp_kind, &resolved_url)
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
        if let Some(po) = graph_p.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
            let dctx = v8::Array::new(mscope, 4);
            let r_num = v8::Number::new(mscope, realm_id as f64);
            let rid_num = v8::Number::new(mscope, resolver_id as f64);
            let url_v = v8_str(mscope, &resolved_url);
            let mt_v = v8::Integer::new(mscope, mod_type_code(mod_type));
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

pub(super) fn compile_and_register_module(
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
        if let Some(&idx) = realm
            .by_key
            .get(&(final_url.to_string(), mod_type))
            .or_else(|| realm.by_key.get(&(req_url.to_string(), mod_type)))
        {
            let reqs = realm.modules[idx].requests.clone();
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
        let name_s = v8_str(wscope, final_url);
        let def_s = v8_str(wscope, "default");
        let module =
            v8::Module::create_synthetic_module(wscope, name_s, &[def_s], worker_json_eval_cb);
        let mod_g = v8::Global::new(wscope, module);
        let val_g = v8::Global::new(wscope, export_val);
        let mut borrow = reg.borrow_mut();
        let realm = borrow
            .realms
            .get_mut(&realm_id)
            .ok_or_else(|| (make_global_type_err(wscope, "Worker realm closed"), false))?;
        let idx = realm.modules.len();
        realm.modules.push(WorkerModEntry {
            handle: mod_g.clone(),
            url: final_url.to_string(),
            requests: Vec::new(),
            json_value: Some(val_g),
        });
        realm.by_key.insert((final_url.to_string(), mod_type), idx);
        realm.by_key.insert((req_url.to_string(), mod_type), idx);
        realm.by_handle.insert(mod_g, idx);
        return Ok((idx, Vec::new()));
    }

    let name_s = v8_str(wscope, final_url);
    let code_s = v8_str(wscope, code);
    let origin = v8::ScriptOrigin::new(
        wscope,
        name_s.into(),
        0,
        0,
        false,
        0,
        None,
        false,
        false,
        true,
        None,
    );
    let (mod_g, requests) = {
        v8::tc_scope!(let tc, wscope);
        let mut source = v8::script_compiler::Source::new(code_s, Some(&origin));
        let maybe_mod = v8::script_compiler::compile_module(tc, &mut source);
        if tc.has_caught() || maybe_mod.is_none() {
            let ex = tc.exception().unwrap_or_else(|| {
                let m = v8_str(tc, "SyntaxError compiling worker module");
                v8::Exception::syntax_error(tc, m)
            });
            let msg = tc.message();
            stamp_err_loc(tc, ex, msg, Some(final_url));
            tc.reset();
            return Err((v8::Global::new(tc, ex), true));
        }
        let module = maybe_mod.unwrap();
        let reqs_fixed = module.get_module_requests();
        let mut reqs = Vec::with_capacity(reqs_fixed.length());
        for i in 0..reqs_fixed.length() {
            let Some(item) = reqs_fixed.get(tc, i) else {
                continue;
            };
            let Ok(mr) = Local::<v8::ModuleRequest>::try_from(item) else {
                continue;
            };
            let spec = mr.get_specifier().to_rust_string_lossy(tc);
            let resolved = match resolve_module_specifier(&spec, final_url) {
                Ok(u) => u,
                Err(e) => {
                    let m = v8_str(tc, &e);
                    return Err((v8::Global::new(tc, v8::Exception::type_error(tc, m)), false));
                }
            };
            let req_type = match parse_worker_import_attrs(tc, mr.get_import_attributes(), true) {
                Ok(t) => t,
                Err(e) => {
                    let m = v8_str(tc, &e);
                    return Err((v8::Global::new(tc, v8::Exception::type_error(tc, m)), false));
                }
            };
            reqs.push((spec, req_type, resolved));
        }
        (v8::Global::new(tc, module), reqs)
    };

    let mut borrow = reg.borrow_mut();
    let realm = borrow
        .realms
        .get_mut(&realm_id)
        .ok_or_else(|| (make_global_type_err(wscope, "Worker realm closed"), false))?;
    let idx = realm.modules.len();
    realm.modules.push(WorkerModEntry {
        handle: mod_g.clone(),
        url: final_url.to_string(),
        requests: requests.clone(),
        json_value: None,
    });
    realm.by_key.insert((final_url.to_string(), mod_type), idx);
    realm.by_key.insert((req_url.to_string(), mod_type), idx);
    realm.by_handle.insert(mod_g, idx);
    Ok((idx, requests))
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
    let (caller_origin, caller_part) = super::worker_d1m::context_partition_key(scope, global);
    if let Some(e) = crate::worker_bridge::blob_registry_get_for_context(
        scope,
        blob_url,
        &caller_origin,
        &caller_part,
    ) {
        return Some((e.bytes.to_vec(), Some(e.mime)));
    }
    let bo = get_prop(scope, global, "__blobObjs")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|m| get_prop(scope, m, blob_url))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let mime = get_prop(scope, bo, "type")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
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
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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
    super::csp_report_d2::flush_csp_violations(scope, global);
    allowed
}

pub(super) fn load_children_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    reg: &WorkerModuleSlot,
    realm_id: u64,
    requests: &[(String, RequestedModuleType, String)],
) -> Option<Local<'s, v8::Value>> {
    load_children_promise_opts(scope, global, reg, realm_id, requests, false)
}

pub(super) fn load_children_promise_opts<'s>(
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
    let pc =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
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
        let loaded = realm.by_key.contains_key(&(req_url.to_string(), mod_type));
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
            mime_ok.then(|| crate::modules::decode_utf8_bom_only(&bytes))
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
    let mt_v = v8::Integer::new(scope, mod_type_code(mod_type));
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
        if let Some(ops) =
            get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if get_prop(scope, ops, "op_csp_fetch_url").is_some_and(|v| v.is_function()) {
                // HTML §10.2.5: initial static module graph fetches use the outside
                // settings object's origin (even when the root script is a `data:` URL;
                // opaque `"null"` applies to dynamic `import()` inside the worker).
                let page_origin = get_prop(scope, global, "location")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|l| get_prop(scope, l, "href"))
                    .filter(|v| v.is_string())
                    .and_then(|v| url::Url::parse(&v.to_rust_string_lossy(scope)).ok())
                    .filter(|u| matches!(u.scheme(), "http" | "https"))
                    .map(|u| u.origin().ascii_serialization())
                    .unwrap_or_else(|| "null".to_string());
                let hdrs_json = match mod_type {
                    RequestedModuleType::Json => r#"{"Accept":"application/json,*/*;q=0.5"}"#,
                    RequestedModuleType::Text => r#"{"Accept":"text/plain,*/*;q=0.5"}"#,
                    _ => "{}",
                };
                let ref_pack = if !ref_pol.is_empty() {
                    format!("{ref_pol}\0{root_url}")
                } else {
                    "\0about:client".to_string()
                };
                let ck = v8_str(scope, doc_csp_kind);
                let cr = v8_str(scope, &creds);
                let hj = v8_str(scope, hdrs_json);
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
                        hj.into(),
                        og.into(),
                        rp.into(),
                    ],
                )
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    super::v8_util::set_priv_bool(scope, init, super::v8_util::PRIV_FETCH_SKIP_DOC_CSP, true);
    if !ref_pol.is_empty() {
        let rpv = v8_str(scope, &ref_pol);
        let rfv = v8_str(scope, &root_url);
        set_prop(scope, init, "referrerPolicy", rpv.into());
        set_prop(scope, init, "referrer", rfv.into());
    }
    if is_dynamic && root_url.to_ascii_lowercase().starts_with("data:") {
        super::v8_util::set_priv_bool(scope, init, super::v8_util::PRIV_FETCH_WORKER_OPAQUE, true);
    }
    let accept_val = match mod_type {
        RequestedModuleType::Json => Some("application/json,*/*;q=0.5"),
        RequestedModuleType::Text => Some("text/plain,*/*;q=0.5"),
        _ => None,
    };
    if let Some(av) = accept_val {
        let hdrs = v8::Object::new(scope);
        let av_s = v8_str(scope, av);
        set_prop(scope, hdrs, "Accept", av_s.into());
        set_prop(scope, init, "headers", hdrs.into());
    }
    let fp = call_global(scope, global, "fetch", &[uv.into(), init.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;

    let f_chk = mk_step_fn(scope, cb_worker_mod_step, "", 1, 1, fbox.into());
    let f_comp = mk_step_fn(scope, cb_worker_mod_step, "", 1, 2, fbox.into());
    let f_clean = mk_step_fn(scope, cb_worker_mod_step, "", 1, 3, fbox.into());
    let p1 = call_method(scope, fp, "then", &[f_chk.into(), f_clean.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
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

fn populate_worker_context(
    scope: &mut v8::PinScope<'_, '_>,
    main_ctx: Local<'_, v8::Context>,
    wself_raw: Local<'_, v8::Object>,
) -> Option<(v8::Global<v8::Context>, v8::Global<v8::Object>)> {
    let global_tmpl = v8::ObjectTemplate::new(scope);
    let mq = main_ctx
        .get_microtask_queue()
        .map(|q| (q as *const v8::MicrotaskQueue).cast_mut());
    let ctx_opts = v8::ContextOptions {
        global_template: Some(global_tmpl),
        microtask_queue: mq,
        ..Default::default()
    };
    let wctx = v8::Context::new(scope, ctx_opts);
    if let Some(parent_slots) = main_ctx.get_slot::<crate::vm::RealmSlots>() {
        wctx.set_slot(parent_slots);
    }
    let tok = main_ctx.get_security_token(scope);
    wctx.set_security_token(tok);
    let proto_opt = wself_raw.get_prototype(scope);
    let keys_args = v8::GetPropertyNamesArgsBuilder::new()
        .mode(v8::KeyCollectionMode::OwnOnly)
        .property_filter(v8::PropertyFilter::ALL_PROPERTIES)
        .build();
    let own_keys = wself_raw.get_own_property_names(scope, keys_args);
    let mut pairs: Vec<(String, Local<v8::Value>)> = Vec::new();
    if let Some(keys) = own_keys {
        for i in 0..keys.length() {
            let Some(k) = keys.get_index(scope, i) else {
                continue;
            };
            if !k.is_string() {
                continue;
            }
            let ks = k.to_rust_string_lossy(scope);
            if REALM_INTRINSICS.contains(&ks.as_str())
                || matches!(
                    ks.as_str(),
                    "window" | "document" | "top" | "parent" | "frames"
                )
            {
                continue;
            }
            if let Some(v) = wself_raw.get(scope, k) {
                pairs.push((ks, v));
            }
        }
    }

    let wctx_g = v8::Global::new(scope, wctx);
    let wglobal_g = {
        v8::scope!(let hs, scope);
        let wctx_l = Local::new(hs, &wctx_g);
        let wscope = &mut v8::ContextScope::new(hs, wctx_l);
        let wg = wctx_l.global(wscope);
        if let Some(proto) = proto_opt {
            let _ = wg.set_prototype(wscope, proto);
        }
        for (ks, val) in pairs {
            set_prop(wscope, wg, &ks, val);
        }
        // Replace module `importScripts` with a function created inside `wctx` so its
        // thrown TypeError is an instance of the worker realm's own `TypeError`.
        let flag = v8::Boolean::new(wscope, false);
        if let Some(imp_fn) = make_native_fn(
            wscope,
            super::worker_scope_d1m::cb_import_scripts_call,
            "importScripts",
            0,
            Some(flag.into()),
        ) {
            set_prop(wscope, wg, "importScripts", imp_fn.into());
        }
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
pub(super) fn start_worker_module<'s>(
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
    let ref_pol = get_prop(scope, owner, "_respReferrerPolicy")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();

    let realm_id = {
        let mut borrow = reg.borrow_mut();
        borrow.next_id += 1;
        borrow.next_id
    };

    let Some((wctx_g, wg_g)) = populate_worker_context(scope, main_ctx, wself_raw) else {
        fire_bootstrap_fail(scope, global, kind, owner);
        return;
    };
    let wglobal = Local::new(scope, &wg_g);

    // Point the worker/SharedWorker state at the real isolated `wctx.global`!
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
                modules: Vec::new(),
                by_key: HashMap::new(),
                by_handle: HashMap::new(),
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

    let Some(deps_p) = load_children_promise(scope, global, &reg, realm_id, &root_reqs)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
