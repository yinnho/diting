//! Recursive module graph loading — the parallel fetch state machine.
//!
//! deno_core's `recursive_load.rs` is a futures-util `Stream`
//! (`FuturesUnordered` + `StreamExt`); ours is the same state machine in
//! std shape: a Vec of pinned load futures polled in order, first-ready
//! wins, per-load `visited` set. The states and the two-case recursion law
//! (already-registered → recurse synchronously deeper; not registered →
//! spawn a load future) are upstream's, verbatim in behavior.
//!
//! Dropped from upstream: `prepare_load` (node resolution), lazy/side/synthetic
//! source registries, redirect aliasing (`visited_as_alias`), source-mapped
//! referrer line/column, import phases. A side load may carry the ROOT
//! source inline (`load_side_es_module_from_code` — the page's inline
//! module runs under the document URL while its imports fetch normally).

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use super::map::{ModuleMap, PreResolvedRequest};
use super::{ModuleError, ModuleId, ModuleLoaderError, ModuleSpecifier, RequestedModuleType};

type ModuleLoadFuture = Pin<Box<dyn Future<Output = Result<ModuleSourceItem, ModuleLoaderError>>>>;

const MAX_LOAD_GRAPH_MODULES: usize = 2048;

/// What a load future yields: the requested URL, post-redirect actual URL,
/// requested module type, and synthesized/raw module source code.
pub(crate) struct ModuleSourceItem {
    pub(crate) requested_url: ModuleSpecifier,
    pub(crate) actual_url: ModuleSpecifier,
    pub(crate) module_type: RequestedModuleType,
    pub(crate) code: String,
}

#[derive(Debug, PartialEq)]
enum LoadState {
    Init,
    LoadingRoot,
    LoadingImports,
    Done,
}

pub(crate) struct RecursiveLoad {
    id: i32,
    /// Dynamic-import roots never register as the main module (upstream's
    /// `is_dynamic` law — `import.meta.main` is the document's own module).
    is_dynamic: bool,
    root_referrer: Option<String>,
    root_module_id: Option<ModuleId>,
    root_module_type: RequestedModuleType,
    resolved_specifier: Option<Result<ModuleSpecifier, ModuleLoaderError>>,
    /// The root module's source, when the embedder supplied it inline
    /// (side loads). Root fetch is skipped; imports fetch normally.
    root_code: Option<String>,
    state: LoadState,
    loader: std::rc::Rc<dyn super::ModuleLoader>,
    map: std::rc::Rc<ModuleMap>,
    pending: Vec<ModuleLoadFuture>,
    ready: VecDeque<Result<ModuleSourceItem, ModuleLoaderError>>,
    visited: HashSet<(ModuleSpecifier, RequestedModuleType)>,
}

impl RecursiveLoad {
    /// A side load: root resolved through the loader against `"."` (the
    /// embedder's root face — import maps must not remap the page's own
    /// module URL), optionally with inline root code.
    pub(crate) fn new_side(
        map: std::rc::Rc<ModuleMap>,
        specifier: &str,
        root_code: Option<String>,
    ) -> Self {
        let resolved = map.resolve(specifier, ".");
        Self::with_resolved(map, resolved, RequestedModuleType::JavaScript, root_code)
    }

    /// A dynamic import: root resolved against the importing module's URL.
    pub(crate) fn new_dynamic(
        map: std::rc::Rc<ModuleMap>,
        _specifier: &str,
        referrer: &str,
        resolved: Result<ModuleSpecifier, ModuleLoaderError>,
        module_type: RequestedModuleType,
    ) -> Self {
        let mut load = Self::with_resolved(map, resolved, module_type, None);
        load.is_dynamic = true;
        if !referrer.is_empty() {
            load.root_referrer = Some(referrer.to_string());
        }
        load
    }

    fn with_resolved(
        map: std::rc::Rc<ModuleMap>,
        resolved: Result<ModuleSpecifier, ModuleLoaderError>,
        root_module_type: RequestedModuleType,
        root_code: Option<String>,
    ) -> Self {
        let loader = map.loader().clone();
        let root_module_id = resolved
            .as_ref()
            .ok()
            .and_then(|spec| map.get_id_typed(spec.as_str(), root_module_type));
        Self {
            id: map.next_load_id(),
            is_dynamic: false,
            root_referrer: None,
            root_module_id,
            root_module_type,
            resolved_specifier: Some(resolved),
            root_code,
            state: LoadState::Init,
            loader,
            map,
            pending: Vec::new(),
            ready: VecDeque::new(),
            visited: HashSet::new(),
        }
    }

    pub(crate) fn id(&self) -> i32 {
        self.id
    }

    pub(crate) fn root_module_id(&self) -> Option<ModuleId> {
        self.root_module_id
    }

    /// Compile a fetched source into the map keyed on `(requested_url, module_type)`
    /// while preserving `actual_url` (post-redirect response URL) as the module's
    /// base URL per HTML §8.1.3.8, then recurse the module's imports.
    pub(crate) fn register(
        &mut self,
        scope: &mut v8::PinScope,
        item: &ModuleSourceItem,
    ) -> Result<ModuleId, ModuleError> {
        let is_root = self.state == LoadState::LoadingRoot;
        let module_id = self.map.new_module_from_js_source(
            scope,
            is_root && !self.is_dynamic,
            item.requested_url.as_str(),
            item.actual_url.as_str(),
            item.module_type,
            &item.code,
        )?;
        if is_root {
            self.root_module_id = Some(module_id);
            self.state = LoadState::LoadingImports;
        }
        self.recurse_imports(module_id)
            .map_err(ModuleError::Loader)?;
        if self.pending.is_empty() && self.ready.is_empty() {
            self.state = LoadState::Done;
        }
        Ok(module_id)
    }

    /// Upstream's `register_and_recurse_inner`: BFS over the module's
    /// (and, synchronously, its already-registered dependents') requests.
    fn recurse_imports(&mut self, root_id: ModuleId) -> Result<(), ModuleLoaderError> {
        let mut queue = VecDeque::new();
        queue.push_back(root_id);
        while let Some(module_id) = queue.pop_front() {
            let referrer = self
                .map
                .get_base_url_by_id(module_id)
                .or_else(|| self.map.get_name_by_id(module_id));
            let requests: Vec<PreResolvedRequest> =
                self.map.get_requests(module_id).unwrap_or_default();
            for request in requests {
                let key = (request.resolved.clone(), request.module_type);
                if self.visited.contains(&key) {
                    continue;
                }
                if self.visited.len() >= MAX_LOAD_GRAPH_MODULES {
                    return Err(ModuleLoaderError::generic(format!(
                        "Module dependency graph exceeded limit of {MAX_LOAD_GRAPH_MODULES} modules"
                    )));
                }
                self.visited.insert(key);
                match self
                    .map
                    .get_id_typed(request.resolved.as_str(), request.module_type)
                {
                    Some(dep_id) => queue.push_back(dep_id),
                    None => {
                        let loader = self.loader.clone();
                        let resolved = request.resolved.clone();
                        let module_type = request.module_type;
                        let referrer_clone = referrer.clone();
                        let fut = async move {
                            match loader.load_with_type(
                                &resolved,
                                referrer_clone.as_deref(),
                                module_type,
                            ) {
                                super::ModuleLoadResponse::Sync(result) => result,
                                super::ModuleLoadResponse::Async(fut) => fut.await,
                            }
                            .map(|source| ModuleSourceItem {
                                requested_url: resolved.clone(),
                                actual_url: source.module_url_found.unwrap_or(resolved),
                                module_type,
                                code: source.code,
                            })
                        };
                        self.pending.push(Box::pin(fut));
                    }
                }
            }
        }
        Ok(())
    }

    /// One stream step, hand-rolled: yields the next fetched source, the
    /// terminal `None`, or a load failure. Mirrors upstream's
    /// `Stream::poll_next` transition table exactly (including the
    /// re-poll after a root dedup and after a visited-redirect future).
    pub(crate) fn poll_next(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<ModuleSourceItem, ModuleLoaderError>>> {
        match self.state {
            LoadState::Init => {
                let resolved = self
                    .resolved_specifier
                    .take()
                    .expect("root specifier is resolved before polling");
                let spec = match resolved {
                    Ok(s) => s,
                    Err(e) => return Poll::Ready(Some(Err(e))),
                };
                let module_type = self.root_module_type;
                self.visited.insert((spec.clone(), module_type));
                if let Some(code) = self.root_code.take() {
                    self.state = LoadState::LoadingRoot;
                    return Poll::Ready(Some(Ok(ModuleSourceItem {
                        requested_url: spec.clone(),
                        actual_url: spec,
                        module_type,
                        code,
                    })));
                }
                if let Some(id) = self.map.get_id_typed(spec.as_str(), module_type) {
                    self.root_module_id = Some(id);
                    self.state = LoadState::LoadingImports;
                    if let Err(e) = self.recurse_imports(id) {
                        self.state = LoadState::Done;
                        return Poll::Ready(Some(Err(e)));
                    }
                    if self.pending.is_empty() {
                        self.state = LoadState::Done;
                    }
                    return self.poll_next(cx);
                }
                let loader = self.loader.clone();
                let root = spec.clone();
                let root_ref = self.root_referrer.clone();
                let fut = async move {
                    match loader.load_with_type(&root, root_ref.as_deref(), module_type) {
                        super::ModuleLoadResponse::Sync(result) => result,
                        super::ModuleLoadResponse::Async(fut) => fut.await,
                    }
                    .map(|source| ModuleSourceItem {
                        requested_url: root.clone(),
                        actual_url: source.module_url_found.unwrap_or(root),
                        module_type,
                        code: source.code,
                    })
                };
                self.pending.push(Box::pin(fut));
                self.state = LoadState::LoadingRoot;
                self.poll_next(cx)
            }
            LoadState::LoadingRoot | LoadState::LoadingImports => {
                // Poll EVERY pending future on each pass before yielding a ready
                // item: newly discovered sibling `import` futures only kick off
                // their async HTTP requests on first poll, so returning early on
                // index 0 would serialize sibling imports behind Sync/faster ones.
                let mut i = 0;
                while i < self.pending.len() {
                    if let Poll::Ready(item) = self.pending[i].as_mut().poll(cx) {
                        drop(self.pending.remove(i));
                        self.ready.push_back(item);
                    } else {
                        i += 1;
                    }
                }
                if let Some(item) = self.ready.pop_front() {
                    return Poll::Ready(Some(item));
                }
                // Upstream's FuturesUnordered law, easy to fumble in a
                // hand-rolled loop: futures still in flight (all Pending)
                // means the STREAM is Pending — Ready(None) is exclusively
                // the empty-stream signal (Done). Conflating the two turns
                // a gated load into a rootless Done.
                if self.pending.is_empty() {
                    self.state = LoadState::Done;
                    Poll::Ready(None)
                } else {
                    Poll::Pending
                }
            }
            LoadState::Done => Poll::Ready(None),
        }
    }
}
