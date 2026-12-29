//! Embedder hooks registered once by upper layers (e.g. `diting_webidl`) so
//! `diting_runtime` stays a pure V8 substrate with zero upward dependency on
//! WebIDL, DOM, or CSS crates.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;

pub type InstallNativeFacesHook = fn(&mut v8::PinScope<'_, '_>, v8::Local<'_, v8::Object>);
pub type CodegenFromStringsHook = for<'s> fn(
    &mut v8::PinScope<'s, '_>,
    v8::Local<'s, v8::Value>,
    bool,
) -> v8::ModifyCodeGenerationFromStringsResult<'s>;
pub type WasmCodegenHook = for<'s> fn(&mut v8::PinScope<'s, '_>, v8::Local<'s, v8::String>) -> bool;
pub type WorkerDynamicImportHook = for<'s, 'i> fn(
    &mut v8::PinScope<'s, 'i>,
    v8::Local<'s, v8::Data>,
    v8::Local<'s, v8::Value>,
    v8::Local<'s, v8::String>,
    v8::Local<'s, v8::FixedArray>,
) -> Option<v8::Local<'s, v8::Promise>>;
pub type WorkerCspHook =
    for<'s, 'i> fn(&mut v8::PinScope<'s, 'i>, v8::Local<'s, v8::Object>, &str, &str) -> bool;
pub type WorkerImportMetaHook = for<'s, 'i> fn(
    &mut v8::PinCallbackScope<'s, 'i>,
    v8::Local<'_, v8::Context>,
    v8::Local<'_, v8::Module>,
    v8::Local<'_, v8::Object>,
) -> bool;

/// Optional callbacks supplied by an upper Web-platform crate (such as
/// `diting_webidl`) at process startup before baking or restoring snapshots.
#[derive(Clone, Copy, Default)]
pub struct RuntimeHooks {
    /// Called at the end of `vm::bake::install_faces` on fresh VMs and
    /// snapshots to install built-in Segment 0 WebIDL faces.
    pub install_native_faces: Option<InstallNativeFacesHook>,
    /// V8 `ModifyCodeGenerationFromStringsCallback` (Trusted Types + CSP).
    pub evaluate_codegen_from_strings: Option<CodegenFromStringsHook>,
    /// V8 `AllowWasmCodeGenerationCallback` (CSP `wasm-unsafe-eval`).
    pub evaluate_wasm_codegen: Option<WasmCodegenHook>,
    /// Worker dynamic `import()` interceptor.
    pub try_worker_dynamic_import: Option<WorkerDynamicImportHook>,
    /// CSP check for dynamic module imports (`script-elem`). Returns true if allowed.
    pub check_worker_csp: Option<WorkerCspHook>,
    /// Worker `import.meta` initializer. Returns true if handled.
    pub try_init_worker_import_meta: Option<WorkerImportMetaHook>,
}

static HOOKS: OnceLock<RuntimeHooks> = OnceLock::new();
static PUBLIC_SUFFIX_CHECKER: OnceLock<fn(&str) -> bool> = OnceLock::new();
static REGISTRABLE_DOMAIN_RESOLVER: OnceLock<fn(&str) -> String> = OnceLock::new();

/// Register process-wide embedder hooks. Idempotent: the first registration wins.
pub fn register_runtime_hooks(hooks: RuntimeHooks) {
    let _ = HOOKS.set(hooks);
}

/// Register the PSL public-suffix predicate (supplied by `diting_js` from
/// `diting_net::site::is_known_public_suffix`) so lower layers (`diting_webidl`)
/// can reject public-suffix `document.domain` relaxations without depending on
/// `diting_net`.
pub fn register_public_suffix_checker(checker: fn(&str) -> bool) {
    let _ = PUBLIC_SUFFIX_CHECKER.set(checker);
}

/// Return whether `host` is a known public suffix according to the registered
/// PSL checker (falls back to `false` if no checker is registered).
#[inline]
pub fn is_known_public_suffix(host: &str) -> bool {
    PUBLIC_SUFFIX_CHECKER
        .get()
        .is_some_and(|checker| checker(host))
}

/// Register the PSL eTLD+1 registrable-domain resolver (supplied by `diting_js`
/// from `diting_net::site::registrable_domain`) so lower layers (`diting_webidl`)
/// compute schemeful sites identically to cookie/Fetch partitioning without
/// depending on `diting_net`.
pub fn register_registrable_domain_resolver(resolver: fn(&str) -> String) {
    let _ = REGISTRABLE_DOMAIN_RESOLVER.set(resolver);
}

/// Resolve `host`'s registrable domain (eTLD+1) using the registered PSL
/// resolver, returning `None` if no resolver has been registered yet.
#[inline]
pub fn registrable_domain(host: &str) -> Option<String> {
    REGISTRABLE_DOMAIN_RESOLVER
        .get()
        .map(|resolver| resolver(host))
}

#[inline]
pub(crate) fn runtime_hooks() -> Option<&'static RuntimeHooks> {
    HOOKS.get()
}

struct BidiCodegenEntry {
    script_id: i32,
    ctx_preload: Rc<BidiPreloadCodegenSlot>,
    expires_at: std::time::Instant,
}

const MAX_BIDI_CODEGEN_ENTRIES: usize = 256;

#[derive(Default)]
struct BidiCodegenState {
    next_token: u64,
    by_token: HashMap<u64, BidiCodegenEntry>,
    by_script_id: HashMap<i32, u32>,
}

impl BidiCodegenState {
    fn prune_expired(&mut self, now: std::time::Instant) {
        if self.by_token.is_empty() {
            return;
        }
        let expired: Vec<u64> = self
            .by_token
            .iter()
            .filter_map(|(&tok, entry)| (now >= entry.expires_at).then_some(tok))
            .collect();
        for tok in expired {
            self.remove(tok);
        }
    }

    fn insert(
        &mut self,
        script_id: i32,
        ctx_preload: Rc<BidiPreloadCodegenSlot>,
        ttl: std::time::Duration,
    ) -> u64 {
        let now = std::time::Instant::now();
        self.prune_expired(now);
        while self.by_token.len() >= MAX_BIDI_CODEGEN_ENTRIES {
            let Some(&oldest_tok) = self.by_token.keys().min() else {
                break;
            };
            self.remove(oldest_tok);
        }
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let tok = self.next_token;
        let cnt = self.by_script_id.entry(script_id).or_insert(0);
        *cnt = cnt.saturating_add(1);
        ctx_preload.0.set(ctx_preload.0.get().saturating_add(1));
        self.by_token.insert(
            tok,
            BidiCodegenEntry {
                script_id,
                ctx_preload,
                expires_at: now.checked_add(ttl).unwrap_or(now),
            },
        );
        tok
    }

    fn remove(&mut self, token: u64) {
        if let Some(entry) = self.by_token.remove(&token) {
            if let Some(cnt) = self.by_script_id.get_mut(&entry.script_id) {
                if *cnt <= 1 {
                    self.by_script_id.remove(&entry.script_id);
                } else {
                    *cnt -= 1;
                }
            }
            let cur = entry.ctx_preload.0.get();
            entry.ctx_preload.0.set(cur.saturating_sub(1));
        }
    }
}

/// Isolate-scoped table of V8 `script_id`s for currently awaiting BiDi/CDP
/// remote evaluations (`awaitPromise: true`). Checked inside V8's
/// `ModifyCodeGenerationFromStringsCallback` so async callbacks compiled by
/// BiDi/CDP bypass host CSP `'unsafe-eval'` / Trusted Types without ever
/// relaxing `Context::set_allow_generation_from_strings` for untrusted page
/// scripts, timers, or listeners.
#[derive(Clone)]
struct BidiCodegenStateSlot(Rc<RefCell<BidiCodegenState>>);

/// Context-scoped counter indicating that an async BiDi/CDP evaluation is
/// awaiting promise settlement in this exact `v8::Context`, allowing trusted
/// host-registered `<preload>` script helpers invoked from that evaluation to
/// perform async codegen without affecting sibling contexts on a `SharedIsolate`.
struct BidiPreloadCodegenSlot(Cell<u32>);

/// RAII guard pinning a compiled BiDi/CDP `script_id` in the isolate's active
/// async-codegen allowlist for the exact lifetime of the awaiting Future.
/// Dropping (on completion, error, timeout, or cancellation) removes the entry
/// synchronously without re-entering V8.
pub struct BidiCodegenScriptGuard {
    state: Rc<RefCell<BidiCodegenState>>,
    token: u64,
}

impl Drop for BidiCodegenScriptGuard {
    fn drop(&mut self) {
        self.state.borrow_mut().remove(self.token);
    }
}

fn ensure_bidi_codegen_slots(
    scope: &mut v8::PinScope<'_, '_>,
) -> (Rc<RefCell<BidiCodegenState>>, Rc<BidiPreloadCodegenSlot>) {
    let state = if let Some(slot) = scope.get_slot::<BidiCodegenStateSlot>() {
        slot.0.clone()
    } else {
        let st = Rc::new(RefCell::new(BidiCodegenState::default()));
        scope.set_slot::<BidiCodegenStateSlot>(BidiCodegenStateSlot(st.clone()));
        st
    };
    let ctx = scope.get_current_context();
    let ctx_preload = if let Some(slot) = ctx.get_slot::<BidiPreloadCodegenSlot>() {
        slot
    } else {
        let slot = Rc::new(BidiPreloadCodegenSlot(Cell::new(0)));
        ctx.set_slot::<BidiPreloadCodegenSlot>(slot.clone());
        slot
    };
    (state, ctx_preload)
}

/// Register `script_id` on the current isolate and increment the active-await
/// counter on the current `v8::Context`. Hold the returned guard across async
/// promise settlement (`awaitPromise: true`).
pub fn register_bidi_codegen_script_id(
    scope: &mut v8::PinScope<'_, '_>,
    script_id: i32,
) -> BidiCodegenScriptGuard {
    let (state, ctx_preload) = ensure_bidi_codegen_slots(scope);
    let token =
        state
            .borrow_mut()
            .insert(script_id, ctx_preload, std::time::Duration::from_secs(300));
    BidiCodegenScriptGuard { state, token }
}

/// Register a token-addressed `script_id` entry (for Promise settlement
/// callbacks where awaiting happens outside `JsRuntime::settle_and_finalize`).
/// Call [`release_bidi_codegen_token`] upon settlement, rejection, or timeout.
pub fn register_bidi_codegen_token(
    scope: &mut v8::PinScope<'_, '_>,
    script_id: i32,
    ttl: std::time::Duration,
) -> u64 {
    let (state, ctx_preload) = ensure_bidi_codegen_slots(scope);
    state.borrow_mut().insert(script_id, ctx_preload, ttl)
}

/// Release a previously registered async-codegen token (idempotent).
pub fn release_bidi_codegen_token(scope: &mut v8::PinScope<'_, '_>, token: u64) {
    if let Some(slot) = scope.get_slot::<BidiCodegenStateSlot>() {
        let state = slot.0.clone();
        state.borrow_mut().remove(token);
    }
}

/// True iff an active BiDi/CDP async evaluation is in flight on this isolate
/// AND the immediate JS caller invoking `eval()` / `new Function()` (walking
/// only through nested `eval` frames) is either a registered BiDi/CDP
/// `script_id` or a trusted host `<preload>` script in the awaiting context.
///
/// Fast path: when no async BiDi/CDP evaluation is in flight, returns `false`
/// immediately with zero V8 stack-trace overhead.
pub(crate) fn is_bidi_codegen_caller(scope: &mut v8::PinScope<'_, '_>) -> bool {
    let Some(slot) = scope.get_slot::<BidiCodegenStateSlot>() else {
        return false;
    };
    let state = slot.0.clone();
    {
        let mut st = state.borrow_mut();
        if st.by_script_id.is_empty() {
            return false;
        }
        st.prune_expired(std::time::Instant::now());
        if st.by_script_id.is_empty() {
            return false;
        }
    }
    // Scope async BiDi/CDP codegen bypass strictly to the `v8::Context` where
    // the BiDi/CDP script was registered: calling `childIframe.contentWindow.eval(...)`
    // from a top-level BiDi script must still enforce the child iframe's own CSP.
    let in_awaiting_ctx = scope
        .get_current_context()
        .get_slot::<BidiPreloadCodegenSlot>()
        .is_some_and(|s| s.0.get() > 0);
    if !in_awaiting_ctx {
        return false;
    }
    let Some(trace) = v8::StackTrace::current_stack_trace(scope, 8) else {
        return false;
    };
    let count = trace.get_frame_count().min(8);
    for i in 0..count {
        let Some(frame) = trace.get_frame(scope, i) else {
            break;
        };
        let sid = frame.get_script_id() as i32;
        if state.borrow().by_script_id.contains_key(&sid) {
            return true;
        }
        // Trusted host-registered preload scripts carry the immutable
        // ScriptOrigin resource name `"<preload>"`; `get_script_name` ignores
        // attacker-controlled `//# sourceURL=` comments.
        if frame
            .get_script_name(scope)
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "<preload>")
        {
            return true;
        }
        // Walk only through nested eval frames; stop at the first non-eval
        // caller so untrusted page scripts never inherit codegen bypass.
        if !frame.is_eval() {
            break;
        }
    }
    false
}
