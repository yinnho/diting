//! Context-parameterized native V8 ES Module graph store shared across child
//! `v8::Context` realms: `<iframe>` subdocuments, Dedicated/Shared Module
//! Workers, and AudioWorklet/PaintWorklet realms.
//!
//! Unifies native `v8::script_compiler::compile_module`, import-attribute
//! validation, `ImportMap` / WHATWG specifier resolution, synthetic default
//! modules (JSON / CSS / Text), instantiate-time O(1) resolution, and module
//! evaluation into a single reusable graph implementation.

use std::collections::HashMap;

use v8::Local;

use super::{
    ImportMap, RequestedModuleType, parse_import_attributes, resolve_module_specifier_str,
};

pub type ChildModuleRequest = (String, RequestedModuleType, String);

pub struct ChildModEntry {
    pub handle: v8::Global<v8::Module>,
    pub url: String,
    pub requests: Vec<ChildModuleRequest>,
    pub synthetic_value: Option<v8::Global<v8::Value>>,
    pub script_id: Option<i32>,
}

pub enum ChildCompileError {
    Syntax {
        exception: v8::Global<v8::Value>,
        message: Option<v8::Global<v8::Message>>,
    },
    ResolveOrAttr {
        exception: v8::Global<v8::Value>,
    },
}

pub enum ChildEvalOutcome {
    Evaluated,
    Pending(v8::Global<v8::Object>),
    LinkError(Option<v8::Global<v8::Value>>),
    EvalError {
        exception: Option<v8::Global<v8::Value>>,
        message: Option<v8::Global<v8::Message>>,
    },
}

#[derive(Default)]
pub struct ChildModuleGraph {
    pub modules: Vec<ChildModEntry>,
    pub by_key: HashMap<(String, RequestedModuleType), usize>,
    pub by_handle: HashMap<v8::Global<v8::Module>, usize>,
    pub import_map: Option<ImportMap>,
}

fn v8_str<'s>(scope: &mut v8::PinScope<'s, '_>, s: &str) -> Local<'s, v8::String> {
    v8::String::new(scope, s).unwrap_or_else(|| v8::String::empty(scope))
}

impl ChildModuleGraph {
    /// Construct a child module graph with an empty WHATWG `ImportMap` (used
    /// by `<iframe>` document realms).
    pub fn with_import_map() -> Self {
        Self {
            import_map: Some(ImportMap::default()),
            ..Self::default()
        }
    }

    /// Parse and merge an inline `<script type="importmap">` JSON payload.
    pub fn merge_import_map(&mut self, json_text: &str, base_url: &str) -> Result<(), String> {
        let parsed = ImportMap::parse(json_text, base_url)?;
        self.import_map
            .get_or_insert_with(ImportMap::default)
            .merge(parsed);
        Ok(())
    }

    /// Resolve a module specifier using this realm's `ImportMap` when present,
    /// or standard WHATWG HTML §8.1.6.1 specifier resolution otherwise.
    pub fn resolve_specifier(&mut self, specifier: &str, referrer: &str) -> Result<String, String> {
        if let Some(ref mut map) = self.import_map
            && let Ok(ref_url) = url::Url::parse(referrer)
        {
            return map.resolve(specifier, &ref_url).map(|u| u.to_string());
        }
        resolve_module_specifier_str(specifier, referrer)
    }

    /// Read-only specifier resolution (for `import.meta.resolve`, which must
    /// not mutate `resolved_modules` if it fails or on read-only queries).
    pub fn resolve_specifier_readonly(
        &self,
        specifier: &str,
        referrer: &str,
    ) -> Result<String, String> {
        if let Some(ref map) = self.import_map
            && let Ok(ref_url) = url::Url::parse(referrer)
        {
            return map
                .resolve_readonly(specifier, &ref_url)
                .map(|u| u.to_string());
        }
        resolve_module_specifier_str(specifier, referrer)
    }

    pub fn contains_key(&self, url: &str, mod_type: RequestedModuleType) -> bool {
        self.by_key.contains_key(&(url.to_string(), mod_type))
    }

    pub fn get_index(&self, url: &str, mod_type: RequestedModuleType) -> Option<usize> {
        self.by_key.get(&(url.to_string(), mod_type)).copied()
    }

    pub fn get_handle(
        &self,
        url: &str,
        mod_type: RequestedModuleType,
    ) -> Option<v8::Global<v8::Module>> {
        let idx = self.get_index(url, mod_type)?;
        self.modules.get(idx).map(|e| e.handle.clone())
    }

    pub fn url_for_handle(&self, mod_g: &v8::Global<v8::Module>) -> Option<&str> {
        let &idx = self.by_handle.get(mod_g)?;
        self.modules.get(idx).map(|e| e.url.as_str())
    }

    pub fn synthetic_value_for_handle(
        &self,
        mod_g: &v8::Global<v8::Module>,
    ) -> Option<v8::Global<v8::Value>> {
        let &idx = self.by_handle.get(mod_g)?;
        self.modules.get(idx)?.synthetic_value.clone()
    }

    /// Compile a JS ES module inside the currently entered target `v8::Context`,
    /// pre-resolve every static import request, and register it in this graph.
    ///
    /// Pass `cache_by_url = false` for inline `<script type="module">` blocks so
    /// multiple inline modules on the same document URL do not alias each other
    /// while still resolving relative imports against `final_url`.
    #[allow(clippy::too_many_arguments)]
    pub fn compile_js_module(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        req_url: &str,
        final_url: &str,
        code: &str,
        allow_css_attr: bool,
        cache_by_url: bool,
    ) -> Result<(usize, Vec<ChildModuleRequest>), ChildCompileError> {
        self.compile_js_module_with_options(
            scope,
            req_url,
            final_url,
            code,
            allow_css_attr,
            cache_by_url,
            None,
        )
    }

    /// Compile a JS ES module with optional per-script [`super::ScriptHostOptions`]
    /// embedded in `ScriptOrigin::host_defined_options`.
    #[allow(clippy::too_many_arguments)]
    pub fn compile_js_module_with_options(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        req_url: &str,
        final_url: &str,
        code: &str,
        allow_css_attr: bool,
        cache_by_url: bool,
        host_opts: Option<&super::ScriptHostOptions>,
    ) -> Result<(usize, Vec<ChildModuleRequest>), ChildCompileError> {
        if cache_by_url
            && let Some(&idx) = self
                .by_key
                .get(&(final_url.to_string(), RequestedModuleType::JavaScript))
                .or_else(|| {
                    self.by_key
                        .get(&(req_url.to_string(), RequestedModuleType::JavaScript))
                })
        {
            let reqs = self.modules[idx].requests.clone();
            return Ok((idx, reqs));
        }

        let name_s = v8_str(scope, final_url);
        let code_s = v8_str(scope, code);
        let host_opts_v8 = host_opts.map(|o| super::host_options::to_v8(o, scope));
        let origin = v8::ScriptOrigin::new(
            scope,
            name_s.into(),
            0,
            0,
            false,
            0,
            None,
            false,
            false,
            true,
            host_opts_v8,
        );
        let (mod_g, script_id, requests) = {
            v8::tc_scope!(let tc, scope);
            let maybe_mod = crate::vm::code_cache::compile_module_cached(tc, code, code_s, &origin);
            if tc.has_caught() || maybe_mod.is_none() {
                let ex = tc.exception().unwrap_or_else(|| {
                    let m = v8_str(tc, "SyntaxError compiling ES module");
                    v8::Exception::syntax_error(tc, m)
                });
                let msg = tc.message().map(|m| v8::Global::new(tc, m));
                crate::tc_reset_safe!(tc);
                return Err(ChildCompileError::Syntax {
                    exception: v8::Global::new(tc, ex),
                    message: msg,
                });
            }
            let module = maybe_mod.unwrap();
            let sid = module.script_id();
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
                let resolved = match self.resolve_specifier(&spec, final_url) {
                    Ok(u) => u,
                    Err(e) => {
                        let m = v8_str(tc, &e);
                        return Err(ChildCompileError::ResolveOrAttr {
                            exception: v8::Global::new(tc, v8::Exception::type_error(tc, m)),
                        });
                    }
                };
                let req_type = match parse_import_attributes(
                    tc,
                    mr.get_import_attributes(),
                    true,
                    allow_css_attr,
                ) {
                    Ok(t) => t,
                    Err(e) => {
                        let m = v8_str(tc, e.message());
                        return Err(ChildCompileError::ResolveOrAttr {
                            exception: v8::Global::new(tc, v8::Exception::type_error(tc, m)),
                        });
                    }
                };
                reqs.push((spec, req_type, resolved));
            }
            (v8::Global::new(tc, module), sid, reqs)
        };

        let idx = self.modules.len();
        self.modules.push(ChildModEntry {
            handle: mod_g.clone(),
            url: final_url.to_string(),
            requests: requests.clone(),
            synthetic_value: None,
            script_id,
        });
        if cache_by_url {
            self.by_key.insert(
                (final_url.to_string(), RequestedModuleType::JavaScript),
                idx,
            );
            self.by_key
                .insert((req_url.to_string(), RequestedModuleType::JavaScript), idx);
        }
        self.by_handle.insert(mod_g, idx);
        Ok((idx, requests))
    }

    /// Register a single-default-export synthetic module (JSON, CSS, or Text)
    /// inside the currently entered target `v8::Context`.
    #[allow(clippy::too_many_arguments)]
    pub fn register_synthetic_module<'s>(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        req_url: &str,
        final_url: &str,
        mod_type: RequestedModuleType,
        default_val: Local<'_, v8::Value>,
        eval_cb: impl v8::MapFnTo<v8::SyntheticModuleEvaluationSteps<'s>>,
    ) -> usize {
        if let Some(&idx) = self
            .by_key
            .get(&(final_url.to_string(), mod_type))
            .or_else(|| self.by_key.get(&(req_url.to_string(), mod_type)))
        {
            return idx;
        }
        let name_s = v8_str(scope, final_url);
        let def_s = v8_str(scope, "default");
        let module = v8::Module::create_synthetic_module(scope, name_s, &[def_s], eval_cb);
        let mod_g = v8::Global::new(scope, module);
        let val_g = v8::Global::new(scope, default_val);
        let idx = self.modules.len();
        self.modules.push(ChildModEntry {
            handle: mod_g.clone(),
            url: final_url.to_string(),
            requests: Vec::new(),
            synthetic_value: Some(val_g),
            script_id: None,
        });
        self.by_key.insert((final_url.to_string(), mod_type), idx);
        self.by_key.insert((req_url.to_string(), mod_type), idx);
        self.by_handle.insert(mod_g, idx);
        idx
    }

    /// O(1) instantiate-time module resolution callback lookup.
    pub fn resolve_for_instantiate(
        &self,
        scope: &mut v8::PinScope<'_, '_>,
        spec_s: &str,
        import_attributes: Local<'_, v8::FixedArray>,
        referrer: Local<'_, v8::Module>,
        allow_css_attr: bool,
    ) -> Option<v8::Global<v8::Module>> {
        let req_type = parse_import_attributes(scope, import_attributes, true, allow_css_attr)
            .unwrap_or(RequestedModuleType::JavaScript);
        let ref_g = v8::Global::new(scope, referrer);
        let &ref_idx = self.by_handle.get(&ref_g)?;
        let entry = self.modules.get(ref_idx)?;
        let (_, _, resolved) = entry
            .requests
            .iter()
            .find(|(s, mt, _)| s == spec_s && *mt == req_type)?;
        let &dep_idx = self.by_key.get(&(resolved.clone(), req_type))?;
        Some(self.modules.get(dep_idx)?.handle.clone())
    }

    /// Instantiate (if `Uninstantiated`) and evaluate module `handle` inside the
    /// currently entered target `v8::Context`.
    pub fn instantiate_and_evaluate<'s>(
        scope: &mut v8::PinScope<'s, '_>,
        module: Local<'_, v8::Module>,
        resolve_cb: impl v8::MapFnTo<v8::ResolveModuleCallback<'s>>,
    ) -> ChildEvalOutcome {
        v8::tc_scope!(let tc, scope);
        match module.get_status() {
            v8::ModuleStatus::Evaluated => return ChildEvalOutcome::Evaluated,
            v8::ModuleStatus::Errored => {
                let ex = module.get_exception();
                return ChildEvalOutcome::EvalError {
                    exception: Some(v8::Global::new(tc, ex)),
                    message: None,
                };
            }
            v8::ModuleStatus::Uninstantiated => {
                let inst = module.instantiate_module(tc, resolve_cb);
                if inst.is_none() || tc.has_caught() {
                    let ex = tc.exception().map(|e| v8::Global::new(tc, e));
                    crate::tc_reset_safe!(tc);
                    return ChildEvalOutcome::LinkError(ex);
                }
            }
            _ => {}
        }
        let ev = module.evaluate(tc);
        if tc.has_caught() || ev.is_none() {
            let ex = tc.exception().map(|e| v8::Global::new(tc, e));
            let msg = tc.message().map(|m| v8::Global::new(tc, m));
            crate::tc_reset_safe!(tc);
            return ChildEvalOutcome::EvalError {
                exception: ex,
                message: msg,
            };
        }
        match ev.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
            Some(po) => ChildEvalOutcome::Pending(v8::Global::new(tc, po)),
            None => ChildEvalOutcome::Evaluated,
        }
    }
}

/// Shared synthetic-module evaluation step for single-`default`-export modules
/// (JSON, CSS `CSSStyleSheet`, and Text).
pub fn eval_synthetic_default<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    module: Local<'s, v8::Module>,
    val_g: Option<v8::Global<v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let val: Local<v8::Value> = val_g
        .map(|g| Local::new(scope, g))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let def_k = v8_str(scope, "default");
    let _ = module.set_synthetic_module_export(scope, def_k, val);
    let resolver = v8::PromiseResolver::new(scope)?;
    let undef = v8::undefined(scope);
    let _ = resolver.resolve(scope, undef.into());
    Some(resolver.get_promise(scope).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::Vm;

    #[test]
    fn child_graph_compile_js_module_hits_code_cache_and_preserves_syntax_errors() {
        let mut src = String::from("const seed = 7;\n");
        let mut i = 0;
        while src.len() < 2600 {
            src.push_str(&format!(
                "function cg_h_{i}(x) {{ return (x ^ {i}) + 1; }}\n"
            ));
            i += 1;
        }
        src.push_str("export const answer = cg_h_0(seed) + 34;\n");

        let before = crate::vm::code_cache::stats();
        let mut vm1 = Vm::new();
        vm1.with_scope(|scope| {
            let mut g = ChildModuleGraph::default();
            let (idx, reqs) = g
                .compile_js_module(
                    scope,
                    "https://a.example/m.mjs",
                    "https://a.example/m.mjs",
                    &src,
                    false,
                    true,
                )
                .ok()
                .expect("first compile must succeed");
            assert_eq!(idx, 0);
            assert!(reqs.is_empty());
        });

        let mut vm2 = Vm::new();
        vm2.with_scope(|scope| {
            let mut g = ChildModuleGraph::default();
            let (idx, _) = g
                .compile_js_module(
                    scope,
                    "https://b.example/m.mjs",
                    "https://b.example/m.mjs",
                    &src,
                    false,
                    true,
                )
                .ok()
                .expect("second compile must hit cache cleanly");
            assert_eq!(idx, 0);

            let bad = format!("{} export const x = {{{{;", " ".repeat(2200));
            let err = g.compile_js_module(
                scope,
                "https://b.example/bad.mjs",
                "https://b.example/bad.mjs",
                &bad,
                false,
                false,
            );
            assert!(matches!(err, Err(ChildCompileError::Syntax { .. })));
        });
        let after = crate::vm::code_cache::stats();
        assert!(
            after.hits > before.hits,
            "second ChildModuleGraph compile must hit code cache (before={}, after={})",
            before.hits,
            after.hits
        );
    }
}
