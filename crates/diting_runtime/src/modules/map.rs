//! The module map — module identity, compile-time import pre-resolution,
//! and V8's instantiation callbacks.
//!
//! Mirrors deno_core 0.411 `modules/map.rs` + `module_map_data.rs`, with
//! the weight we don't carry cut away (each cut noted): no module types
//! beyond JavaScript (no JSON/text/bytes/wasm synthetic modules), no
//! redirect aliasing (`module_url_found` — our loader keys under the
//! specified URL), no code cache, no source-map extraction, no lazy/side
//! module registries, no import-graph instrumentation, no snapshot
//! sidecar, no import attributes (parsed and ignored — the spec-level
//! `with { type: "json" }` gate would reject as a loader error long before
//! here, same as a browser refusing the MIME), no import phases
//! (`import.source`/`import.defer`).
//!
//! The instantiate-time resolve callback answers from the COMPILE-TIME
//! pre-resolved request table ([`ModuleInfo::requests`]) — the loader is
//! not consulted during instantiation. Upstream's
//! `LoadingInternalModulesGuard`/ext-scheme validation goes with the ext
//! machinery; upstream's transient `*const Self` slot annex (multi-realm
//! isolates sharing a map per realm) collapses into our permanent
//! `Rc<ModuleMap>` isolate slot — one context per Vm, so the map IS the
//! isolate's map, and the annex's unsound-looking raw pointer disappears.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::task::Waker;

use super::load::RecursiveLoad;
use super::{ModuleId, ModuleLoadId, ModuleLoader, ModuleLoaderError, RequestedModuleType};

pub(crate) const MAX_REGISTERED_MODULES: usize = 4096;
pub(crate) const MAX_DYNAMIC_IMPORTS_INFLIGHT: usize = 256;

/// Error from validating import attributes (`with { ... }`).
#[derive(Debug, Clone)]
pub enum ImportAttrError {
    /// An attribute key other than `"type"` was provided (static import -> SyntaxError,
    /// dynamic import -> TypeError).
    UnsupportedKey(String),
    /// An unsupported `"type"` value was provided (static & dynamic import -> TypeError).
    InvalidType(String),
}

impl ImportAttrError {
    pub fn message(&self) -> &str {
        match self {
            ImportAttrError::UnsupportedKey(m) | ImportAttrError::InvalidType(m) => m,
        }
    }
}

/// Extract raw `(key, value)` pairs from a V8 import attributes FixedArray.
pub(crate) fn extract_import_attribute_pairs(
    scope: &v8::PinScope<'_, '_>,
    attrs: v8::Local<'_, v8::FixedArray>,
    has_positions: bool,
) -> Vec<(String, String)> {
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
        let Ok(k_str) = v8::Local::<v8::String>::try_from(k_data) else {
            i += stride;
            continue;
        };
        let Ok(v_str) = v8::Local::<v8::String>::try_from(v_data) else {
            i += stride;
            continue;
        };
        pairs.push((
            k_str.to_rust_string_lossy(scope),
            v_str.to_rust_string_lossy(scope),
        ));
        i += stride;
    }
    pairs
}

/// Parse V8 import attributes FixedArray (`has_positions = true` for static
/// imports where V8 emits `[key, value, offset, ...]`, `false` for dynamic
/// `import()` where V8 emits `[key, value, ...]`). Set `allow_css = false` for
/// Worker/Worklet contexts where CSS modules are disallowed.
pub fn parse_import_attributes(
    scope: &v8::PinScope<'_, '_>,
    attrs: v8::Local<'_, v8::FixedArray>,
    has_positions: bool,
    allow_css: bool,
) -> Result<RequestedModuleType, ImportAttrError> {
    let pairs = extract_import_attribute_pairs(scope, attrs, has_positions);
    for (key, _) in &pairs {
        if key != "type" {
            return Err(ImportAttrError::UnsupportedKey(format!(
                "Import attribute \"{key}\" is not supported"
            )));
        }
    }
    let mut module_type = RequestedModuleType::JavaScript;
    for (_, val) in pairs {
        module_type = match val.as_str() {
            "json" => RequestedModuleType::Json,
            "css" if allow_css => RequestedModuleType::Css,
            "text" => RequestedModuleType::Text,
            other => {
                return Err(ImportAttrError::InvalidType(format!(
                    "\"{other}\" is not a valid module type"
                )));
            }
        };
    }
    Ok(module_type)
}

/// One pre-resolved import edge, captured at compile time.
#[derive(Debug, Clone)]
pub(crate) struct PreResolvedRequest {
    /// The specifier EXACTLY as written in the source (the lookup key V8
    /// hands back at instantiation).
    pub(crate) specifier_key: String,
    /// Module type requested via `with { type: "..." }`.
    pub(crate) module_type: RequestedModuleType,
    /// The URL that specifier resolved to through the loader.
    pub(crate) resolved: url::Url,
}

/// Bookkeeping for one compiled (or parse-errored) module.
#[derive(Clone)]
pub(crate) struct ModuleInfo {
    /// Request URL (module map key).
    pub(crate) name: String,
    /// Post-redirect response URL (used for `import.meta.url`, `import.meta.resolve`,
    /// and resolving relative child imports).
    pub(crate) base_url: String,
    pub(crate) requests: Vec<PreResolvedRequest>,
    /// Cached JS parse/specifier/attribute error `(js_err_slot_id, exception)` per HTML
    /// §8.1.3.8 "module script parse error" so every graph referencing this module
    /// observes the exact same JS error object (`===`).
    pub(crate) parse_error: Option<(usize, v8::Global<v8::Value>)>,
}

struct ModuleMapData {
    /// The compiled modules, index = ModuleId (`None` when the module recorded a parse error).
    handles: Vec<Option<v8::Global<v8::Module>>>,
    /// Inverted index: module handle → its id.
    handles_inverted: HashMap<v8::Global<v8::Module>, usize>,
    info: Vec<ModuleInfo>,
    /// `(request_url, module_type)` → id (per HTML spec, redirects are distinct map entries).
    by_name: HashMap<(String, RequestedModuleType), ModuleId>,
    main_module_id: Option<ModuleId>,
}

impl ModuleMapData {
    #[allow(
        clippy::too_many_arguments,
        reason = "internal constructor mapping directly onto ModuleInfo fields"
    )]
    fn create_module_info(
        &mut self,
        name: String,
        base_url: String,
        module_type: RequestedModuleType,
        handle: Option<v8::Global<v8::Module>>,
        main: bool,
        requests: Vec<PreResolvedRequest>,
        parse_error: Option<(usize, v8::Global<v8::Value>)>,
    ) -> ModuleId {
        let id = self.handles.len();
        if let Some(ref h) = handle {
            self.handles_inverted.insert(h.clone(), id);
        }
        self.handles.push(handle);
        self.info.push(ModuleInfo {
            name: name.clone(),
            base_url,
            requests,
            parse_error,
        });
        self.by_name.insert((name, module_type), id);
        if main {
            self.main_module_id = Some(id);
        }
        id
    }
}

/// Stash an exact V8 exception object in a hidden non-enumerable array
/// `globalThis.__diting_modErrs` so side-module callers (`scripts.rs`) can
/// report the exact same JS object (`===`) without losing identity across
/// `ModuleEvalError(String)`.
pub(crate) fn stash_module_error_in_js(
    scope: &mut v8::PinScope<'_, '_>,
    exc: v8::Local<'_, v8::Value>,
) -> usize {
    let global = scope.get_current_context().global(scope);
    let Some(key) = v8::String::new(scope, "__diting_modErrs") else {
        return 0;
    };
    let arr = global
        .get(scope, key.into())
        .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| {
            let a = v8::Array::new(scope, 0);
            let _ = global.define_own_property(
                scope,
                key.into(),
                a.into(),
                v8::PropertyAttribute::DONT_ENUM,
            );
            a
        });
    let idx = arr.length();
    let _ = arr.set_index(scope, idx, exc);
    idx as usize
}

/// Strip synthetic `#inline-module-<n>` suffixes used to disambiguate inline
/// `<script type="module">` entries in the module map so `import.meta.url`
/// equals the document/base URL per WHATWG HTML §8.1.3.8.2.
pub(crate) fn strip_inline_module_marker(url: &str) -> &str {
    if let Some(pos) = url.rfind("#inline-module-") {
        let tail = &url[pos + "#inline-module-".len()..];
        if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
            return &url[..pos];
        }
    }
    url
}

/// A dynamic import whose module is evaluating under top-level await:
/// the promise here is V8's INTERNAL evaluation promise (not the user's
/// import promise) — settled by [`super::eval`]'s wake handlers.
pub(crate) struct DynImportEvaluation {
    pub(crate) load_id: ModuleLoadId,
    pub(crate) module_id: ModuleId,
    pub(crate) promise: v8::Global<v8::Promise>,
}

/// The isolate's module state. One per Vm, stored in an isolate slot as
/// `Rc<ModuleMap>` — every V8 callback (instantiate resolve, import.meta,
/// dynamic import) recovers it from there with no closure capture.
pub struct ModuleMap {
    loader: Rc<dyn ModuleLoader>,
    data: RefCell<ModuleMapData>,
    next_load_id: Cell<i32>,
    /// Dynamic imports that have not settled: load id → the user's
    /// promise resolver.
    pub(crate) dynamic_import_map: RefCell<HashMap<ModuleLoadId, v8::Global<v8::PromiseResolver>>>,
    /// In-flight dynamic-import graph loads.
    pub(crate) pending_dynamic_loads: RefCell<Vec<RecursiveLoad>>,
    /// Dynamic imports whose module evaluation promise is pending (TLA).
    pub(crate) pending_dyn_evaluations: RefCell<Vec<DynImportEvaluation>>,
    /// Resolvers waiting on a module whose TLA evaluation is still pending
    /// (duplicate `import()` of an evaluating module).
    pub(crate) pending_tla_waiters:
        RefCell<HashMap<ModuleId, Vec<v8::Global<v8::PromiseResolver>>>>,
    /// A static (non-dynamic) module evaluation is in flight — its then2
    /// handlers clear this. The host's loop condition reads it.
    pub(crate) pending_mod_evaluation: Cell<bool>,
    /// The host loop's waker, registered on every module-progress poll.
    /// Module-side completions (TLA handlers, evaluation wakeups) wake it
    /// so the loop re-polls.
    pub(crate) waker: RefCell<Option<Waker>>,
}

impl ModuleMap {
    pub fn new(loader: Rc<dyn ModuleLoader>) -> Self {
        Self {
            loader,
            data: RefCell::new(ModuleMapData {
                handles: Vec::new(),
                handles_inverted: HashMap::new(),
                info: Vec::new(),
                by_name: HashMap::new(),
                main_module_id: None,
            }),
            next_load_id: Cell::new(0),
            dynamic_import_map: RefCell::new(HashMap::new()),
            pending_dynamic_loads: RefCell::new(Vec::new()),
            pending_dyn_evaluations: RefCell::new(Vec::new()),
            pending_tla_waiters: RefCell::new(HashMap::new()),
            pending_mod_evaluation: Cell::new(false),
            waker: RefCell::new(None),
        }
    }

    pub(crate) fn loader(&self) -> &Rc<dyn ModuleLoader> {
        &self.loader
    }

    /// Resolve a specifier through the loader (import-map and base-url
    /// territory). The public face for graph loading; instantiation never
    /// calls this (pre-resolved table).
    pub(crate) fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
    ) -> Result<url::Url, ModuleLoaderError> {
        self.loader.resolve(specifier, referrer)
    }

    pub(crate) fn next_load_id(&self) -> ModuleLoadId {
        let id = self.next_load_id.get();
        self.next_load_id.set(id + 1);
        id
    }

    /// Module id by registered `(name, module_type)` (the map is the graph's registry).
    pub(crate) fn get_id_typed(
        &self,
        name: &str,
        module_type: RequestedModuleType,
    ) -> Option<ModuleId> {
        self.data
            .borrow()
            .by_name
            .get(&(name.to_string(), module_type))
            .copied()
    }

    pub(crate) fn get_handle(&self, id: ModuleId) -> Option<v8::Global<v8::Module>> {
        self.data.borrow().handles.get(id).and_then(Clone::clone)
    }

    pub(crate) fn get_name_by_id(&self, id: ModuleId) -> Option<String> {
        self.data.borrow().info.get(id).map(|i| i.name.clone())
    }

    pub(crate) fn get_base_url_by_id(&self, id: ModuleId) -> Option<String> {
        self.data.borrow().info.get(id).map(|i| i.base_url.clone())
    }

    /// A module's pre-resolved import edges (the recursive loader's walk
    /// list).
    pub(crate) fn get_requests(&self, id: ModuleId) -> Option<Vec<PreResolvedRequest>> {
        self.data.borrow().info.get(id).map(|i| i.requests.clone())
    }

    pub(crate) fn get_name_by_module(&self, module: &v8::Global<v8::Module>) -> Option<String> {
        let data = self.data.borrow();
        data.handles_inverted
            .get(module)
            .and_then(|id| data.info.get(*id).map(|i| i.name.clone()))
    }

    pub(crate) fn get_base_url_by_module(&self, module: &v8::Global<v8::Module>) -> Option<String> {
        let data = self.data.borrow();
        data.handles_inverted
            .get(module)
            .and_then(|id| data.info.get(*id).map(|i| i.base_url.clone()))
    }

    /// Depth-first pre-order search from `root_id` for the first cached parse
    /// error in the module graph (HTML §8.1.3.8 "find the first parse error").
    pub(crate) fn find_parse_error_dfs(
        &self,
        root_id: ModuleId,
    ) -> Option<(usize, v8::Global<v8::Value>, String)> {
        let data = self.data.borrow();
        let mut visited = std::collections::HashSet::new();
        let mut stack = vec![root_id];
        while let Some(cur) = stack.pop() {
            if !visited.insert(cur) {
                continue;
            }
            let Some(info) = data.info.get(cur) else {
                continue;
            };
            if let Some((err_id, ref exc)) = info.parse_error {
                return Some((err_id, exc.clone(), info.base_url.clone()));
            }
            // Push in reverse source order so LIFO pops in source order.
            for req in info.requests.iter().rev() {
                if let Some(&dep_id) = data
                    .by_name
                    .get(&(req.resolved.to_string(), req.module_type))
                {
                    if !visited.contains(&dep_id) {
                        stack.push(dep_id);
                    }
                }
            }
        }
        None
    }

    /// Compile a module's source and register it under `(name, module_type)`
    /// while using `base_url` (post-redirect URL) for `import.meta.url` and
    /// resolving child specifiers.
    ///
    /// Parse, unsupported-attribute, specifier, and invalid-type errors are
    /// cached on the module record (per HTML §8.1.3.8) rather than immediately
    /// aborting graph loading, so sibling network errors take priority and
    /// duplicate references receive the exact same JS error object (`===`).
    pub(crate) fn new_module_from_js_source(
        &self,
        scope: &mut v8::PinScope,
        main: bool,
        name: &str,
        base_url: &str,
        module_type: RequestedModuleType,
        code: &str,
    ) -> Result<ModuleId, super::ModuleError> {
        if let Some(id) = self.get_id_typed(name, module_type) {
            if main {
                self.data.borrow_mut().main_module_id = Some(id);
            }
            return Ok(id);
        }
        if self.data.borrow().handles.len() >= MAX_REGISTERED_MODULES {
            return Err(super::ModuleError::Loader(ModuleLoaderError::generic(
                format!("Maximum registered modules ({MAX_REGISTERED_MODULES}) exceeded"),
            )));
        }

        let clean_base = strip_inline_module_marker(base_url);
        let Some(name_str) = safe_module_v8_str(scope, clean_base) else {
            return Err(super::ModuleError::Loader(ModuleLoaderError::generic(
                "Module name exceeds V8 string limit",
            )));
        };
        let Some(source_str) = safe_module_v8_str(scope, code) else {
            return Err(super::ModuleError::Loader(ModuleLoaderError::generic(
                "Module source exceeds V8 string limit",
            )));
        };
        // is_module = true: the origin is what makes script_compiler treat
        // this as ESM (imports legal, strict mode implied). Attach host-defined
        // options so closures / eval / Function inside the module inherit its
        // base URL, CSP nonce, credentials mode, and referrer policy.
        let host_opts = self
            .loader
            .host_options_for_module(name, clean_base)
            .unwrap_or_else(|| super::ScriptHostOptions {
                base_url: clean_base.to_string(),
                credentials: "same-origin".to_string(),
                ..Default::default()
            });
        let host_opts_v8 = host_opts.to_v8(scope);
        let origin = v8::ScriptOrigin::new(
            scope,
            name_str.into(),
            0,
            0,
            false,
            0,
            None,
            false,
            false,
            true,
            Some(host_opts_v8),
        );

        let register_parse_err =
            |scope: &mut v8::PinScope<'_, '_>, exc: v8::Local<'_, v8::Value>| -> ModuleId {
                let err_id = stash_module_error_in_js(scope, exc);
                let exc_g = v8::Global::new(scope, exc);
                self.data.borrow_mut().create_module_info(
                    name.to_string(),
                    base_url.to_string(),
                    module_type,
                    None,
                    main,
                    Vec::new(),
                    Some((err_id, exc_g)),
                )
            };

        v8::tc_scope!(let tc, scope);
        let maybe_module =
            crate::vm::code_cache::compile_module_cached(tc, code, source_str, &origin);
        if tc.has_caught() {
            if tc.has_terminated() || tc.is_execution_terminating() {
                return Err(super::ModuleError::Terminated);
            }
            let Some(exception) = tc.exception() else {
                tc.reset();
                return Err(super::ModuleError::Terminated);
            };
            tc.reset();
            return Ok(register_parse_err(tc, exception));
        }
        let Some(module) = maybe_module else {
            if tc.has_terminated() || tc.is_execution_terminating() {
                return Err(super::ModuleError::Terminated);
            }
            return Err(super::ModuleError::Loader(ModuleLoaderError::generic(
                "V8 failed to compile module without an exception",
            )));
        };
        if let Some(sid) = module.script_id() {
            self.loader
                .on_module_compiled(sid, name, clean_base, &host_opts);
        }

        let requests_fixed = module.get_module_requests();
        // Pass 1 (HostGetSupportedImportAttributes): reject unsupported
        // attribute keys with SyntaxError BEFORE resolving specifiers or
        // validating `type` values across the module (WPT
        // `import-attributes/invalid-import-errors-order.html`).
        for i in 0..requests_fixed.length() {
            let Some(module_request) = requests_fixed
                .get(tc, i)
                .and_then(|d| v8::Local::<v8::ModuleRequest>::try_from(d).ok())
            else {
                continue;
            };
            let pairs =
                extract_import_attribute_pairs(tc, module_request.get_import_attributes(), true);
            for (key, _) in &pairs {
                if key != "type" {
                    let msg = safe_module_v8_str(
                        tc,
                        &format!("Import attribute \"{key}\" is not supported"),
                    )
                    .unwrap_or_else(|| v8::String::empty(tc));
                    let exc = v8::Exception::syntax_error(tc, msg);
                    return Ok(register_parse_err(tc, exc));
                }
            }
        }

        // Pass 2: resolve each specifier against `base_url` and validate `type`
        // attribute value (both produce TypeError per HTML §8.1.3.8).
        let mut requests = Vec::with_capacity(requests_fixed.length());
        for i in 0..requests_fixed.length() {
            let Some(module_request) = requests_fixed
                .get(tc, i)
                .and_then(|d| v8::Local::<v8::ModuleRequest>::try_from(d).ok())
            else {
                continue;
            };
            let specifier_key = module_request.get_specifier().to_rust_string_lossy(tc);
            let resolved = match self.loader.resolve(&specifier_key, base_url) {
                Ok(u) => u,
                Err(e) => {
                    let msg = safe_module_v8_str(tc, e.message())
                        .unwrap_or_else(|| v8::String::empty(tc));
                    let exc = v8::Exception::type_error(tc, msg);
                    return Ok(register_parse_err(tc, exc));
                }
            };
            let req_type = match parse_import_attributes(
                tc,
                module_request.get_import_attributes(),
                true,
                self.loader.allow_css_modules(),
            ) {
                Ok(t) => t,
                Err(e) => {
                    let msg = safe_module_v8_str(tc, e.message())
                        .unwrap_or_else(|| v8::String::empty(tc));
                    let exc = match e {
                        ImportAttrError::UnsupportedKey(_) => v8::Exception::syntax_error(tc, msg),
                        ImportAttrError::InvalidType(_) => v8::Exception::type_error(tc, msg),
                    };
                    return Ok(register_parse_err(tc, exc));
                }
            };
            requests.push(PreResolvedRequest {
                specifier_key,
                module_type: req_type,
                resolved,
            });
        }

        let handle = v8::Global::new(tc, module);
        let id = self.data.borrow_mut().create_module_info(
            name.to_string(),
            base_url.to_string(),
            module_type,
            Some(handle),
            main,
            requests,
            None,
        );
        Ok(id)
    }

    /// Instantiate a registered module graph, returning the exact cached JS
    /// error `(err_slot_id, exception)` on parse or instantiation error.
    pub(crate) fn instantiate_module_raw(
        &self,
        scope: &mut v8::PinScope,
        id: ModuleId,
    ) -> Result<(), (Option<usize>, String, super::ModuleError)> {
        // 1. Parse errors across the entire reachable graph take priority over
        //    instantiation and evaluation errors (HTML §8.1.3.8).
        if let Some((err_id, exc, url)) = self.find_parse_error_dfs(id) {
            return Err((Some(err_id), url, super::ModuleError::Exception(exc)));
        }

        v8::tc_scope!(let tc, scope);

        let Some(handle) = self.get_handle(id) else {
            let url = self.get_base_url_by_id(id).unwrap_or_default();
            return Err((
                None,
                url,
                super::ModuleError::Loader(ModuleLoaderError::generic(
                    "Module has no compiled record",
                )),
            ));
        };
        let module = v8::Local::new(tc, handle);

        // Already evaluated (successfully or with an evaluation error): let the
        // evaluation step report any remembered evaluation exception.
        if module.get_status() != v8::ModuleStatus::Uninstantiated {
            return Ok(());
        }

        let instantiate_result = module.instantiate_module(tc, Self::module_resolve_callback);
        if instantiate_result.is_none() {
            if tc.has_terminated() || tc.is_execution_terminating() {
                return Err((None, String::new(), super::ModuleError::Terminated));
            }
            let Some(exception) = tc.exception() else {
                tc.reset();
                return Err((None, String::new(), super::ModuleError::Terminated));
            };
            tc.reset();
            let err_id = stash_module_error_in_js(tc, exception);
            let exc_g = v8::Global::new(tc, exception);
            let url = self.get_base_url_by_id(id).unwrap_or_default();
            return Err((Some(err_id), url, super::ModuleError::Exception(exc_g)));
        }
        Ok(())
    }

    /// Side-module instantiation entry point called by `Vm`: encodes cached JS
    /// parse/instantiation errors with `__DITING_MOD_ERR__:<slot>:<url>` so
    /// `Page::execute_scripts` can report the exact JS error object (`===`) to
    /// `window` and distinguish JS module errors from fetch/network errors.
    pub(crate) fn instantiate_module(
        &self,
        scope: &mut v8::PinScope,
        id: ModuleId,
    ) -> Result<(), super::ModuleError> {
        match self.instantiate_module_raw(scope, id) {
            Ok(()) => Ok(()),
            Err((Some(err_id), url, super::ModuleError::Exception(exc_g))) => {
                let clean = strip_inline_module_marker(&url);
                let exc_local = v8::Local::new(scope, exc_g);
                let detail = exc_local
                    .to_string(scope)
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let msg = if detail.is_empty() {
                    format!("__DITING_MOD_ERR__:{err_id}:{clean}")
                } else {
                    format!("__DITING_MOD_ERR__:{err_id}:{clean}\n{detail}")
                };
                Err(super::ModuleError::Loader(ModuleLoaderError::generic(msg)))
            }
            Err((_, _, other)) => Err(other),
        }
    }

    /// V8's instantiate-time resolve hook: (context, specifier,
    /// import_attributes, referrer) → the referrer's pre-resolved module
    /// for that specifier. Answers from the compile-time table — O(1), no
    /// loader call. A miss is a broken graph invariant, thrown as
    /// TypeError (upstream's face for the same condition).
    fn module_resolve_callback<'s>(
        context: v8::Local<'s, v8::Context>,
        specifier: v8::Local<'s, v8::String>,
        import_attributes: v8::Local<'s, v8::FixedArray>,
        referrer: v8::Local<'s, v8::Module>,
    ) -> Option<v8::Local<'s, v8::Module>> {
        crate::op_reg::guard_v8_boundary(None, || {
            // SAFETY: CallbackScope can be safely constructed from Local<Context>
            v8::callback_scope!(unsafe scope, context);
            let module_map = module_map_from_context(context, scope);

            let referrer_global = v8::Global::new(scope, referrer);
            let specifier_str = specifier.to_rust_string_lossy(scope);
            let allow_css = module_map
                .as_ref()
                .is_none_or(|m| m.loader.allow_css_modules());
            let req_type = parse_import_attributes(scope, import_attributes, true, allow_css)
                .unwrap_or(RequestedModuleType::JavaScript);

            let referrer_name = module_map
                .as_ref()
                .and_then(|m| m.get_name_by_module(&referrer_global));

            // The pre-resolved table answers directly; the registry lookup rides
            // the same Option chain. A miss anywhere is a broken graph invariant
            // (compile pre-resolves every edge the loader accepted).
            let module = module_map.as_ref().and_then(|module_map| {
                let data = module_map.data.borrow();
                let info = data
                    .handles_inverted
                    .get(&referrer_global)
                    .and_then(|id| data.info.get(*id))?;
                let request = info
                    .requests
                    .iter()
                    .find(|r| r.specifier_key == specifier_str && r.module_type == req_type)?;
                let id = data
                    .by_name
                    .get(&(request.resolved.to_string(), request.module_type))
                    .copied()?;
                data.handles.get(id).and_then(Clone::clone)
            });

            let Some(module) = module else {
                let err_text = format!(
                    r#"Cannot resolve module "{specifier_str}" from "{}""#,
                    referrer_name.as_deref().unwrap_or("<unknown>")
                );
                if let Some(msg) = safe_module_v8_str(scope, &err_text) {
                    scope.throw_exception(v8::Exception::type_error(scope, msg));
                }
                return None;
            };
            Some(v8::Local::new(scope, module))
        })
    }

    /// Store the host event-loop waker without entering V8 so dynamic imports
    /// started later in a microtask can still wake the loop via [`Self::wake`].
    pub(crate) fn register_waker(&self, waker: &std::task::Waker) {
        let mut slot = self.waker.borrow_mut();
        if !slot.as_ref().is_some_and(|cur| cur.will_wake(waker)) {
            *slot = Some(waker.clone());
        }
    }

    /// Wake the host loop (module-side completion: TLA handler ran,
    /// evaluation promise settled).
    pub(crate) fn wake(&self) {
        // Take first, wake after: the waker runs synchronously, and a
        // `RefMut` temporary in an `if let` scrutinee lives through the
        // block (edition 2021) — the layout_run double-borrow shape.
        let waker = self.waker.borrow_mut().take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub fn has_pending_dynamic_imports(&self) -> bool {
        !self.pending_dynamic_loads.borrow().is_empty()
            || !self.pending_dyn_evaluations.borrow().is_empty()
            || !self.pending_tla_waiters.borrow().is_empty()
            || !self.dynamic_import_map.borrow().is_empty()
    }

    pub fn has_pending_module_evaluation(&self) -> bool {
        self.pending_mod_evaluation.get()
    }

    /// Release every `v8::Global` handle and break internal `Rc<ModuleMap>`
    /// cycles (`pending_dynamic_loads`) during per-context teardown so V8 can
    /// collect the context immediately without waiting on an isolate drop.
    pub(crate) fn clear_globals(&self) {
        {
            let mut data = self.data.borrow_mut();
            data.handles.clear();
            data.handles_inverted.clear();
            data.info.clear();
            data.by_name.clear();
            data.main_module_id = None;
        }
        self.dynamic_import_map.borrow_mut().clear();
        self.pending_dynamic_loads.borrow_mut().clear();
        self.pending_dyn_evaluations.borrow_mut().clear();
        self.pending_tla_waiters.borrow_mut().clear();
        self.waker.borrow_mut().take();
        self.pending_mod_evaluation.set(false);
    }
}

/// Legacy isolate slot type kept as a fallback for bare-isolate callers.
pub(crate) type ModuleSlot = Rc<ModuleMap>;

pub(crate) fn module_map_from_context(
    context: v8::Local<'_, v8::Context>,
    scope: &v8::Isolate,
) -> Option<Rc<ModuleMap>> {
    if let Some(realm) = context
        .get_slot::<crate::vm::RealmSlots>()
        .or_else(|| crate::vm::active_realm_slots(scope))
    {
        return realm.modules.borrow().clone();
    }
    scope.get_slot::<ModuleSlot>().cloned()
}

/// The PinScope flavor — trait-shape callbacks (Function builders, the
/// dynamic-import host hook) and Vm-side code read the realm's module map here.
pub(crate) fn module_map_from_scope(scope: &v8::PinScope) -> Option<Rc<ModuleMap>> {
    if let Some(realm) = crate::vm::realm_slots_from_scope(scope) {
        return realm.modules.borrow().clone();
    }
    scope.get_slot::<ModuleSlot>().cloned()
}

/// Build a `v8::String` that never panics on oversized error/specifier messages
/// across the `extern "C"` V8 boundary: truncates on a UTF-8 char boundary if
/// `v8::String::new` returns `None`.
pub(crate) fn safe_module_v8_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    s: &str,
) -> Option<v8::Local<'s, v8::String>> {
    if let Some(v) = v8::String::new(scope, s) {
        return Some(v);
    }
    let mut end = s.len().min(4096);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    v8::String::new(scope, &s[..end]).or_else(|| v8::String::new(scope, "Module error"))
}

fn import_meta_resolve_callback(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue,
) {
    crate::op_reg::guard_v8_fn(scope, args, rv, |scope, args, mut rv| {
        // HTML §8.1.3.8.2: specifier is coerced with ToString(specifier) (0 args -> "undefined").
        let Some(spec_val) = args.get(0).to_string(scope) else {
            return;
        };
        let specifier = spec_val.to_rust_string_lossy(scope);
        let referrer = args.data().to_rust_string_lossy(scope);
        let Some(module_map) = module_map_from_scope(scope) else {
            if let Some(msg) = safe_module_v8_str(scope, "Module resolution is unavailable") {
                let exc = v8::Exception::type_error(scope, msg);
                scope.throw_exception(exc);
            }
            return;
        };
        match module_map.resolve(&specifier, &referrer) {
            Ok(url) => {
                if let Some(s) = v8::String::new(scope, url.as_str()) {
                    rv.set(s.into());
                }
            }
            Err(e) => {
                if let Some(msg) = safe_module_v8_str(scope, e.message()) {
                    let exc = v8::Exception::type_error(scope, msg);
                    scope.throw_exception(exc);
                }
            }
        }
    });
}

/// `import.meta` initialization: `url`, `main`, and `resolve(specifier)` per
/// WHATWG HTML §8.1.3.8.2. Called once per module, on first access.
pub extern "C" fn initialize_import_meta_object_callback(
    context: v8::Local<v8::Context>,
    module: v8::Local<v8::Module>,
    meta: v8::Local<v8::Object>,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        initialize_import_meta_object_callback_inner(context, module, meta);
    }));
}

fn initialize_import_meta_object_callback_inner(
    context: v8::Local<v8::Context>,
    module: v8::Local<v8::Module>,
    meta: v8::Local<v8::Object>,
) {
    // SAFETY: CallbackScope can be safely constructed from Local<Context>
    v8::callback_scope!(unsafe scope, context);
    if let Some(init_meta) =
        crate::hooks::runtime_hooks().and_then(|h| h.try_init_worker_import_meta)
    {
        if init_meta(scope, context, module, meta) {
            return;
        }
    }
    let Some(module_map) = module_map_from_context(context, scope) else {
        return;
    };
    let module_global = v8::Global::new(scope, module);
    let Some(name) = module_map.get_name_by_module(&module_global) else {
        return;
    };
    let base_url = module_map
        .get_base_url_by_module(&module_global)
        .unwrap_or_else(|| name.clone());
    let display_url = strip_inline_module_marker(&base_url);
    let main = {
        let main_id = module_map.data.borrow().main_module_id;
        main_id.is_some_and(|id| module_map.get_name_by_id(id).as_deref() == Some(name.as_str()))
    };

    let Some(url_key) = v8::String::new(scope, "url") else {
        return;
    };
    let Some(url_val) = safe_module_v8_str(scope, display_url) else {
        return;
    };
    meta.create_data_property(scope, url_key.into(), url_val.into());

    if let Some(main_key) = v8::String::new(scope, "main") {
        let main_val = v8::Boolean::new(scope, main);
        meta.create_data_property(scope, main_key.into(), main_val.into());
    }

    if let Some(resolve_fn) = v8::Function::builder(import_meta_resolve_callback)
        .data(url_val.into())
        .length(1)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        if let Some(fn_name) = v8::String::new(scope, "resolve") {
            resolve_fn.set_name(fn_name);
            meta.create_data_property(scope, fn_name.into(), resolve_fn.into());
        }
    }
}
