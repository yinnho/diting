//! Real per-`<iframe>` child `v8::Context` lifecycle, execution, and registry.
//!
//! Each live `_IframeWindow` receives its own bare V8 `Context` inside the
//! page's `v8::Isolate` (sharing the parent `MicrotaskQueue`, `security_token`,
//! and `RealmSlots` via `diting_runtime::vm::inherit_realm_slots`) with:
//! - Genuine per-realm ECMAScript intrinsics (`Object`, `Array`, `Function`,
//!   `Promise`, `Error`, `RegExp`, `Date`, `Map`, `Set`, `TypedArray`s, `eval`,
//!   etc. — distinct from the parent realm);
//! - Native V8 global scope and cross-script global lexical environment
//!   (`let`/`const`/`class`/`var`/`function` without `with(__scope)` or regex
//!   hoisting);
//! - Prototype linkage `child_proxy -> inner_global -> child_proto -> win` so
//!   all DOM/WebIDL properties (`document`, `location`, `history`, `parent`,
//!   `top`, `frameElement`, `fetch`, `postMessage`, `setTimeout`, ...) resolve
//!   through the prototype chain while child intrinsics and author globals live
//!   directly on the child global object;
//! - Deterministic `clear_all_slots()` disposal on navigation replacement,
//!   iframe detachment, and parent realm teardown (preventing `ContextAnnex`
//!   reference cycles).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use v8::{self, Local, PropertyAttribute};

use crate::dom_wrapper::{
    ChildGlobalLookup, UnwrapWinLookup, iframe_fast_ctx_id_of_win, iframe_fast_dispose_child_ctx,
    iframe_fast_is_global_xo_or_sb, iframe_fast_is_win_xo_or_sb, iframe_fast_register_child_global,
    iframe_fast_top_global_for_child, iframe_fast_unwrap_win, iframe_fast_win_for_child,
};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_fn, as_obj, priv_get, priv_get_obj, priv_key_bytes, priv_set, prop_bool, prop_fn, prop_i32,
    prop_obj, prop_u32, webidl_cb,
};
use crate::webidl::dom::custom_elements::ce_registry_store as ce_store;
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};

const PRIV_IFRAME_CTX_ID: &[u8] = b"diting#iframeCtxId";
pub(crate) const PRIV_IFRAME_DISPOSED: &[u8] = b"diting#iframeDisposed";
const PRIV_IFRAME_CHILD_WIN: &[u8] = b"diting#iframeChildWin";
pub(super) const PRIV_IFRAME_CHILD_TOP_GLOBAL: &[u8] = b"diting#iframeChildTopGlobal";
const PRIV_IFRAME_IS_XO_OR_SB: &[u8] = b"diting#iframeIsXoOrSb";
const PRIV_PROXY_REALM_MAP: &[u8] = b"diting#g:proxyRealmMap";
pub(crate) const PRIV_ORIG_CHILD_EVAL: &[u8] = b"diting#origChildEval";
pub(crate) const PRIV_INCUMBENT_CHILD_EVAL: &[u8] = b"diting#incumbentChildEval";

webidl_cb!(fn cb_child_incumbent_eval(scope, args, mut rv) -> Option<()> {
    let d = crate::webidl::core::v8_util::as_arr(args.data())?;
    let orig_eval = crate::webidl::core::v8_util::idx_fn(scope, d, 0)?;
    let top_g = crate::webidl::core::v8_util::idx_obj(scope, d, 1)?;
    let win = crate::webidl::core::v8_util::idx_obj(scope, d, 2)?;
    let saved = super::iframe_nav::swap_incumbent_window(scope, top_g, win.into());
    let argc = args.length().max(0) as usize;
    let mut fwd = Vec::with_capacity(argc);
    for i in 0..argc {
        fwd.push(args.get(i as i32));
    }
    let (res, ex, term) = {
        v8::tc_scope!(let tc, scope);
        let r = orig_eval.call(tc, args.this().into(), &fwd);
        let t = tc.has_terminated() || tc.is_execution_terminating();
        let e = if !t && tc.has_caught() {
            let x = tc.exception();
            tc.reset();
            x
        } else {
            None
        };
        (r, e, t)
    };
    if !term {
        super::iframe_nav::restore_incumbent_window(scope, top_g, saved);
        if let Some(e) = ex {
            scope.throw_exception(e);
            return None;
        }
        if let Some(v) = res {
            rv.set(v);
        }
    }
});

/// True when `_IframeWindow` `win` belongs to a cross-origin or opaque-sandboxed
/// iframe that must remain isolated from the parent realm.
pub(crate) fn is_win_xo_or_sb(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> bool {
    if let Some(v) = iframe_fast_is_win_xo_or_sb(scope, win) {
        return v;
    }
    let win = unwrap_iframe_win(scope, Local::new(scope, win));
    priv_get(scope, win, PRIV_IFRAME_IS_XO_OR_SB).is_some_and(|v| v.boolean_value(scope))
}

/// True when `global` is the global object of a cross-origin or opaque-sandboxed
/// child iframe `v8::Context`.
pub(crate) fn is_global_xo_or_sb(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    if let Some(v) = iframe_fast_is_global_xo_or_sb(scope, global) {
        return v;
    }
    priv_get(scope, global, PRIV_IFRAME_IS_XO_OR_SB).is_some_and(|v| v.boolean_value(scope))
}

/// Window and EventTarget methods installed as thin child-context-bound
/// forwarders on `child_proto` (between `inner_global` and `win`) so bare
/// global calls — in sloppy scripts, `"use strict"` scripts, and ES modules —
/// coerce `this = undefined` to `child_proxy` rather than `top_global`.
#[rustfmt::skip]
const CHILD_BOUND_METHODS: &[&str] = &[
    "addEventListener", "removeEventListener", "dispatchEvent", "when",
    "postMessage", "setTimeout", "clearTimeout", "setInterval", "clearInterval",
    "requestAnimationFrame", "cancelAnimationFrame", "getComputedStyle", "matchMedia",
    "getSelection", "fetch", "close", "focus", "blur", "scrollTo", "scroll", "scrollBy",
    "reportError", "queueMicrotask", "structuredClone", "atob", "btoa",
    "createImageBitmap", "requestIdleCallback", "cancelIdleCallback", "open", "stop", "print",
];

#[derive(Default)]
pub(super) struct IframeGcState {
    pub(super) disposed_since_gc: u32,
    pub(super) disposed_tiny_since_gc: u32,
    pub(super) disposed_dom_nodes: usize,
    pub(super) last_disposed_nodes: usize,
    pub(super) base_dom_len: Option<usize>,
    pub(super) last_pressure_at: Option<std::time::Instant>,
    pub(super) pending_flags: u8,
    pub(super) shadow_sticky_at: Option<std::time::Instant>,
    pub(super) sticky_shadow_count: usize,
    pub(super) shadow_misses: u8,
    pub(super) pending_cur_nodes: usize,
}

pub(super) const GC_CRITICAL: u8 = 1 << 0;
pub(super) const GC_NODE_CRIT: u8 = 1 << 1;
pub(super) const GC_NODE_DRIVEN: u8 = 1 << 2;
pub(super) const GC_MEM_DRIVEN: u8 = 1 << 3;
pub(super) const GC_SHADOW: u8 = 1 << 4;

#[derive(Default)]
pub(crate) struct IframeContextRegistry {
    next_id: u32,
    pub(crate) contexts: HashMap<u32, v8::Global<v8::Context>>,
    pub(super) modules: HashMap<u32, super::iframe_module::IframeModuleRealm>,
    /// V8 script IDs compiled inside each live child iframe context so disposal
    /// can prune `ScriptCtxRegistry` entries for that iframe immediately.
    script_ids: HashMap<u32, Vec<i32>>,
    pub(crate) iso_contexts: HashMap<i64, v8::Global<v8::Context>>,
    /// Maps CDP isolated `world_id` -> owning child iframe `ctx_id` so detaching
    /// or navigating a child iframe evicts its isolated-world contexts too.
    pub(super) iso_owners: HashMap<i64, u32>,
    pub(super) gc: IframeGcState,
    registered_frame_nids: Vec<i32>,
    registered_non_nid_frames: u32,
    any_iframe_domain_set: bool,
}

impl IframeContextRegistry {
    fn clear_maps(&mut self) {
        self.modules.clear();
        self.script_ids.clear();
        self.iso_owners.clear();
        self.gc = IframeGcState::default();
        self.registered_frame_nids.clear();
        self.registered_non_nid_frames = 0;
        self.any_iframe_domain_set = false;
    }

    pub(super) fn note_gc_after(
        &mut self,
        sh: Option<(usize, usize)>,
        before: usize,
        after: usize,
        cur: usize,
    ) {
        let g = &mut self.gc;
        if let Some((before_sh, rem_sh)) = sh {
            if rem_sh == 0 {
                (g.sticky_shadow_count, g.shadow_misses, g.shadow_sticky_at) = (0, 0, None);
            } else if rem_sh < before_sh {
                (g.sticky_shadow_count, g.shadow_misses) = (0, 1);
            } else {
                g.shadow_misses = g.shadow_misses.saturating_add(1);
                if g.shadow_misses >= 2 {
                    (g.sticky_shadow_count, g.shadow_sticky_at) =
                        (rem_sh, Some(std::time::Instant::now()));
                }
            }
        }
        let cur_rem = if before.saturating_sub(after) < cur {
            cur.min(after)
        } else {
            0
        };
        g.disposed_dom_nodes = cur_rem;
        if self.contexts.is_empty() {
            g.base_dom_len = Some(after.saturating_sub(cur_rem));
        }
    }

    pub(crate) fn clear_with_scope(&mut self, scope: &mut v8::PinScope<'_, '_, ()>) {
        self.clear_maps();
        let all: Vec<_> = self
            .contexts
            .drain()
            .map(|(_, c)| c)
            .chain(self.iso_contexts.drain().map(|(_, c)| c))
            .collect();
        for ctx_g in all {
            Local::new(scope, &ctx_g).clear_all_slots();
        }
    }

    pub(crate) fn clear(&mut self) {
        self.clear_maps();
        self.contexts.clear();
        self.iso_contexts.clear();
    }

    fn dispose_id(&mut self, scope: &mut v8::PinScope<'_, '_>, id: u32) -> bool {
        use std::time::Duration;
        const HIGH_MEM: usize = 256 * 1024 * 1024;
        const MID_MEM: usize = 128 * 1024 * 1024;
        const LOW_MEM: usize = 96 * 1024 * 1024;
        const NODE_MOD: usize = 1_500;
        const NODE_MOD_BIG: usize = 4_500;
        const NODE_DETACHED_CHURN: usize = 12_000;
        const NODE_CRIT: usize = 25_000;
        self.modules.remove(&id);
        ce_store::purge_iframe_ce_by_ctx_id(scope, id);
        iframe_fast_dispose_child_ctx(scope, id);
        if let Some(sids) = self.script_ids.remove(&id)
            && !sids.is_empty()
        {
            crate::document::prune_script_ctx_for_iframe(scope, &sids, None);
        }
        let mut should_pressure = false;
        if let Some(ctx_g) = self.contexts.remove(&id) {
            {
                v8::scope!(let inner, scope);
                Local::new(inner, &ctx_g).clear_all_slots();
            }
            drop(ctx_g);
            scope.context_disposed_notification(v8::ContextDependants::SomeDependants);
            let _ = crate::dom_wrapper::prune_dead_doc_root_nids_and_drain(scope, -1);
            crate::dom_wrapper::iframe_fast_prune_dead(scope);
            let g = &mut self.gc;
            let cur = std::mem::take(&mut g.last_disposed_nodes);
            let is_tiny = cur <= 16;
            if is_tiny {
                g.disposed_tiny_since_gc = g.disposed_tiny_since_gc.saturating_add(1);
                if g.disposed_tiny_since_gc >= 6 {
                    g.disposed_tiny_since_gc = 0;
                    g.disposed_since_gc = g.disposed_since_gc.saturating_add(1);
                }
            } else {
                g.disposed_since_gc = g.disposed_since_gc.saturating_add(1);
            }
            let dom_len = super::iframe_cleanup_extra::dom_tree_len(scope);
            let base = g.base_dom_len.map_or(dom_len.saturating_sub(cur), |b| {
                b.min(dom_len.saturating_sub(cur))
            });
            g.base_dom_len = Some(base);
            let growth = dom_len.saturating_sub(base.saturating_add(cur));
            let prior = g.disposed_dom_nodes.saturating_sub(cur);
            let unreclaimed = growth.min(prior);
            if growth < prior {
                g.disposed_dom_nodes = cur.saturating_add(growth);
            }
            let hs = scope.get_heap_statistics();
            let live_bytes = hs.used_heap_size().saturating_add(hs.external_memory());
            let cd_ok = |ms| {
                g.last_pressure_at
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(ms))
            };
            let mem_critical = live_bytes > HIGH_MEM && cd_ok(1500);
            let node_crit = !mem_critical && unreclaimed >= NODE_CRIT;
            let detached_churn = !mem_critical && growth >= NODE_DETACHED_CHURN && cd_ok(500);
            let node_mod = !mem_critical
                && (node_crit
                    || detached_churn
                    || (!is_tiny
                        && ((unreclaimed >= NODE_MOD && g.disposed_since_gc >= 4)
                            || (unreclaimed >= NODE_MOD_BIG && g.disposed_since_gc >= 2))));
            let mem_mod = !mem_critical
                && !node_mod
                && cd_ok(500)
                && ((!is_tiny && g.disposed_since_gc >= 5 && live_bytes > LOW_MEM)
                    || (g.disposed_since_gc >= 3 && live_bytes > MID_MEM));
            let det_shadows = if !mem_critical && self.contexts.is_empty() {
                super::iframe_cleanup_extra::detached_shadow_root_count(scope)
            } else {
                0
            };
            if det_shadows == 0 {
                (g.sticky_shadow_count, g.shadow_misses) = (0, 0);
            }
            let shadow_cleanup = det_shadows > 0
                && det_shadows > g.sticky_shadow_count
                && g.shadow_sticky_at
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(2000));
            let flags = (u8::from(mem_critical) * GC_CRITICAL)
                | (u8::from(node_crit) * GC_NODE_CRIT)
                | (u8::from(node_mod) * GC_NODE_DRIVEN)
                | (u8::from(mem_mod) * GC_MEM_DRIVEN)
                | (u8::from(shadow_cleanup) * GC_SHADOW);
            if flags != 0 {
                g.disposed_since_gc = 0;
                g.disposed_tiny_since_gc = 0;
                g.disposed_dom_nodes = cur;
                g.last_pressure_at = Some(std::time::Instant::now());
                g.pending_flags |= flags;
                g.pending_cur_nodes = cur;
                should_pressure = true;
            }
        }
        let dead_worlds: Vec<i64> = self
            .iso_owners
            .iter()
            .filter_map(|(&wid, &owner)| (owner == id).then_some(wid))
            .collect();
        for wid in dead_worlds {
            self.iso_owners.remove(&wid);
            if let Some(iso_g) = self.iso_contexts.remove(&wid) {
                v8::scope!(let inner, scope);
                let local_ctx = Local::new(inner, &iso_g);
                if local_ctx != inner.get_current_context() {
                    local_ctx.clear_all_slots();
                }
            }
        }
        should_pressure
    }
}

pub(crate) type IframeContextSlot = Rc<RefCell<IframeContextRegistry>>;

pub(super) fn ensure_iframe_ctx_reg(scope: &mut v8::PinScope<'_, '_>) -> IframeContextSlot {
    if let Some(realm) = crate::realm_state::ensure_realm_from_scope(scope) {
        let mut slot = realm.iframe_contexts.borrow_mut();
        return slot
            .get_or_insert_with(|| Rc::new(RefCell::new(IframeContextRegistry::default())))
            .clone();
    }
    if let Some(slot) = scope.get_slot::<IframeContextSlot>() {
        return slot.clone();
    }
    let reg = Rc::new(RefCell::new(IframeContextRegistry::default()));
    scope.set_slot::<IframeContextSlot>(reg.clone());
    reg
}

pub(super) fn iframe_ctx_reg(scope: &v8::PinScope<'_, '_>) -> Option<IframeContextSlot> {
    if let Some(slot) =
        crate::dom_wrapper::with_fast_realm(scope, |st| st.iframe_contexts.borrow().clone())
    {
        return slot;
    }
    scope.get_slot::<IframeContextSlot>().cloned()
}

#[inline]
fn with_iframe_ctx_reg_ref<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&IframeContextRegistry) -> R,
) -> Option<R> {
    let mut f = Some(f);
    if let Some(out) = crate::dom_wrapper::with_fast_realm(scope, |st| {
        let g = st.iframe_contexts.borrow();
        g.as_ref().map(|r| (f.take().unwrap())(&r.borrow()))
    }) {
        return out;
    }
    let slot = scope.get_slot::<IframeContextSlot>()?;
    let b = slot.borrow();
    Some((f.take().unwrap())(&b))
}

#[inline]
pub(crate) fn set_registered_frame_nid(
    scope: &mut v8::PinScope<'_, '_>,
    nid: Option<i32>,
    add: bool,
) {
    let reg = if add {
        Some(ensure_iframe_ctx_reg(scope))
    } else {
        iframe_ctx_reg(scope)
    };
    let Some(reg) = reg else { return };
    let mut b = reg.borrow_mut();
    match (add, nid.filter(|&n| n >= 0)) {
        (true, Some(n)) if !b.registered_frame_nids.contains(&n) => b.registered_frame_nids.push(n),
        (true, Some(_)) => {}
        (true, None) => b.registered_non_nid_frames = b.registered_non_nid_frames.saturating_add(1),
        (false, Some(n)) => {
            if let Some(p) = b.registered_frame_nids.iter().position(|&x| x == n) {
                b.registered_frame_nids.swap_remove(p);
            }
        }
        (false, None) => {
            b.registered_non_nid_frames = b.registered_non_nid_frames.saturating_sub(1)
        }
    }
}

#[inline]
pub(crate) fn with_registered_frames_fast<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&[i32], u32) -> R,
) -> Option<R> {
    with_iframe_ctx_reg_ref(scope, |b| {
        f(&b.registered_frame_nids, b.registered_non_nid_frames)
    })
}

#[inline]
pub(crate) fn has_registered_frames_fast(scope: &v8::PinScope<'_, '_>) -> bool {
    with_registered_frames_fast(scope, |n, non| !n.is_empty() || non > 0).unwrap_or(false)
}

#[inline]
pub(crate) fn mark_iframe_domain_set(scope: &mut v8::PinScope<'_, '_>) {
    ensure_iframe_ctx_reg(scope)
        .borrow_mut()
        .any_iframe_domain_set = true;
}

#[inline]
pub(crate) fn any_iframe_domain_set(scope: &v8::PinScope<'_, '_>) -> bool {
    with_iframe_ctx_reg_ref(scope, |b| b.any_iframe_domain_set).unwrap_or(false)
}

pub(crate) fn ctx_id_for_context(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<'_, v8::Context>,
) -> Option<u32> {
    let reg = iframe_ctx_reg(scope)?;
    let borrow = reg.borrow();
    for (&id, c_g) in &borrow.contexts {
        if Local::new(scope, c_g) == ctx {
            return Some(id);
        }
    }
    None
}

pub(crate) fn ctx_id_of_win(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> Option<u32> {
    if let Some(Some(id)) = iframe_fast_ctx_id_of_win(scope, win) {
        return Some(id);
    }
    priv_get(scope, win, PRIV_IFRAME_CTX_ID)
        .and_then(|v| v.uint32_value(scope))
        .filter(|&id| id > 0)
}

webidl_cb!(fn cb_child_method_forward(scope, args, mut rv) -> Option<()> {
    let orig = as_fn(args.data())?;
    let cur_global = scope.get_current_context().global(scope);
    let from_xo = is_global_xo_or_sb(scope, cur_global) || is_global_xo_or_sb(scope, args.this());
    let argc = args.length().max(0) as usize;
    let mut fwd = Vec::with_capacity(argc);
    for i in 0..argc {
        let a = args.get(i as i32);
        if from_xo
            && let Some(f) = as_fn(a) {
                crate::realm_state::record_xo_child_script_id(scope, f.script_id());
            }
        fwd.push(a);
    }
    if from_xo {
        rv_opt(
            &mut rv,
            super::iframe_xo_wrap::call_xo_forwarded(
                scope,
                orig,
                args.this().into(),
                &fwd,
                false,
            ),
        );
    } else {
        rv_opt(&mut rv, orig.call(scope, args.this().into(), &fwd));
    }
});

fn ensure_proxy_realm_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(wm) = priv_get_obj(scope, top_global, PRIV_PROXY_REALM_MAP) {
        return Some(wm);
    }
    let wm_ctor = prop_fn(scope, top_global, "WeakMap")?;
    let wm = wm_ctor.new_instance(scope, &[])?;
    priv_set(scope, top_global, PRIV_PROXY_REALM_MAP, wm.into());
    Some(wm)
}

webidl_cb!(fn cb_child_proxy_revocable(scope, args, mut rv) -> Option<()> {
    let data = Local::<v8::Array>::try_from(args.data()).ok()?;
    let orig = data.get_index(scope, 0).and_then(as_fn)?;
    let top_global = data.get_index(scope, 1).and_then(as_obj)?;
    let win = data.get_index(scope, 2).and_then(as_obj)?;
    let argc = args.length().max(0) as usize;
    let mut fwd = Vec::with_capacity(argc);
    for i in 0..argc {
        fwd.push(args.get(i as i32));
    }
    let res = orig.call(scope, args.this().into(), &fwd)?;
    if let Some(res_obj) = as_obj(res)
        && let Some(proxy_v) = crate::webidl::fetch::blob_form::get_prop(scope, res_obj, "proxy")
            && proxy_v.is_object()
                && let Some(wm) = ensure_proxy_realm_map(scope, top_global) {
                    let _ = crate::webidl::core::value_families::call_method(
                        scope,
                        wm,
                        "set",
                        &[proxy_v, win.into()],
                    );
                }
    rv.set(res);
});

/// Look up the `_IframeWindow` associated with an arbitrary JS object's realm
/// (including revoked `Proxy` instances created via `iframe.Proxy.revocable`).
pub(crate) fn object_iframe_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return None;
    }
    if obj.is_proxy()
        && let Some(wm) = priv_get_obj(scope, top_global, PRIV_PROXY_REALM_MAP)
        && let Some(w) =
            crate::webidl::core::value_families::call_method(scope, wm, "get", &[obj.into()])
                .and_then(as_obj)
    {
        return Some(w);
    }
    let ctx = obj.get_creation_context(scope)?;
    if ctx == scope.get_current_context() {
        return None;
    }
    let cg = ctx.global(scope);
    win_for_child_global(scope, cg)
}

/// Return the `v8::Context` for `obj`'s realm, including revoked `Proxy`
/// objects created inside an iframe child context.
pub(crate) fn object_realm_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Context>> {
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return Some(scope.get_current_context());
    }
    if obj.is_proxy()
        && let Some(wm) = priv_get_obj(scope, top_global, PRIV_PROXY_REALM_MAP)
        && let Some(w) =
            crate::webidl::core::value_families::call_method(scope, wm, "get", &[obj.into()])
                .and_then(as_obj)
    {
        return existing_child_context_for_win(scope, w);
    }
    obj.get_creation_context(scope)
}

/// Look up the `_IframeWindow` backing object for a child `v8::Context` global
/// (`JSGlobalProxy` or inner `JSGlobalObject`).
pub(crate) fn win_for_child_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return None;
    }
    match iframe_fast_win_for_child(scope, obj) {
        ChildGlobalLookup::Hit(w) => Some(w),
        ChildGlobalLookup::MissKnownNotChild => None,
        ChildGlobalLookup::Fallback => priv_get_obj(scope, obj, PRIV_IFRAME_CHILD_WIN),
    }
}

/// True when `obj` is the global proxy of a CDP isolated world `v8::Context`.
pub(crate) use super::iframe_isolated::{
    cb_cdp_call_isolated_world, cb_cdp_dispose_isolated_world, cb_cdp_eval_isolated_world,
    is_isolated_world_global,
};

/// Look up the top-level main `Vm` global object associated with a child
/// `v8::Context` global.
pub(crate) fn top_global_for_child_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return None;
    }
    match iframe_fast_top_global_for_child(scope, obj) {
        ChildGlobalLookup::Hit(g) => Some(g),
        ChildGlobalLookup::MissKnownNotChild => None,
        ChildGlobalLookup::Fallback => priv_get_obj(scope, obj, PRIV_IFRAME_CHILD_TOP_GLOBAL),
    }
}

/// If `obj` is an iframe child `v8::Context` global or `_iframeWinProxy`,
/// return its backing `_IframeWindow`; otherwise return `obj` unchanged.
pub(crate) fn unwrap_iframe_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    match iframe_fast_unwrap_win(scope, obj) {
        UnwrapWinLookup::Unwrapped(w) => return w,
        UnwrapWinLookup::AlreadyBackingWin => return obj,
        UnwrapWinLookup::Fallback => {}
    }
    if let Some(w) = win_for_child_global(scope, obj) {
        return w;
    }
    if let Some(el) = super::iframe_proxy::unwrap_window_proxy_el(scope, obj, obj)
        && let Some(w) = prop_obj(scope, el, "_iframeWin")
    {
        return w;
    }
    obj
}

/// Return the existing child `v8::Context` for `_IframeWindow` `win` without
/// creating one.
pub(crate) fn existing_child_context_for_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Context>> {
    let id = ctx_id_of_win(scope, win)?;
    with_iframe_ctx_reg_ref(scope, |b| {
        b.contexts.get(&id).map(|ctx_g| Local::new(scope, ctx_g))
    })
    .flatten()
}

/// Return the existing child `v8::Context`'s global proxy (`JSGlobalProxy`)
/// for `_IframeWindow` `win` without creating one.
pub(crate) fn existing_child_global_for_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let ctx = existing_child_context_for_win(scope, win)?;
    Some(ctx.global(scope))
}

/// Get or lazily create the real child `v8::Context` for `_IframeWindow` `win`.
///
/// Returns `None` if `win` is already closed (`win.closed === true`).
pub(crate) fn ensure_child_context_for_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Context>> {
    let win = unwrap_iframe_win(scope, Local::new(scope, win));
    if let Some(existing) = existing_child_context_for_win(scope, win) {
        return Some(existing);
    }
    if prop_bool(scope, win, "closed") {
        return None;
    }

    let top_global = top_global_for_child_global(scope, parent_global)
        .unwrap_or_else(|| Local::new(scope, parent_global));
    let reg = ensure_iframe_ctx_reg(scope);
    let ctx_id = {
        let mut borrow = reg.borrow_mut();
        borrow.next_id = borrow.next_id.wrapping_add(1).max(1);
        borrow.next_id
    };

    let main_ctx = scope.get_current_context();
    // Deserialize the bare ECMAScript-only snapshot context (zero main-window
    // WebIDL own properties, CSP/TT codegen gate enabled).
    let child_ctx = crate::webidl::core::v8_util::new_bare_child_context(scope, main_ctx);

    let child_ctx_g = v8::Global::new(scope, child_ctx);
    {
        v8::scope!(let hs, scope);
        let child_ctx_l = Local::new(hs, &child_ctx_g);
        let cscope = &mut v8::ContextScope::new(hs, child_ctx_l);
        let child_proxy = child_ctx_l.global(cscope);

        // Wrap child's Function / AsyncFunction / GeneratorFunction /
        // AsyncGeneratorFunction constructors for Trusted Types & CSP samples,
        // and install child-realm `Function.prototype.toString` masking up front
        // so all subsequent native helpers register cleanly in this child realm.
        crate::webidl::security::trusted_types_sinks::wrap_function_ctor_family_in_context(
            cscope,
            child_proxy,
            false,
        );
        crate::webidl::core::bootstrap::install_child_fn_tostring(cscope, child_proxy);
        crate::webidl::security::csp_report::install_wasm_compile_streaming(cscope, child_proxy);

        let is_xo_or_sb = super::iframe_nav::frame_el_of_win(cscope, win)
            .is_some_and(|fe| !super::iframe_nav::is_same_origin_with_host(cscope, top_global, fe));
        let xo_flag = v8::Boolean::new(cscope, is_xo_or_sb);
        priv_set(cscope, win, PRIV_IFRAME_IS_XO_OR_SB, xo_flag.into());
        priv_set(cscope, child_proxy, PRIV_IFRAME_IS_XO_OR_SB, xo_flag.into());
        let child_obj_proto =
            prop_obj(cscope, child_proxy, "Object").and_then(|c| get_prop(cscope, c, "prototype"));
        let child_err_proto =
            prop_obj(cscope, child_proxy, "Error").and_then(|c| get_prop(cscope, c, "prototype"));

        // Build `child_proto` between `inner_global` and the backing window so
        // bare global calls to Window / EventTarget methods inherit `child_ctx`
        // as their creation context and coerce `this = undefined` to `child_proxy`.
        //
        // For cross-origin or opaque-sandboxed iframes (`is_xo_or_sb`), NEVER
        // attach parent-realm `win` directly onto `child_proto`'s prototype
        // chain (which would let `Object.getPrototypeOf(Object.getPrototypeOf(window))`
        // reach `_IframeWindow.prototype -> Window.prototype -> EventTarget.prototype
        // -> parent Object.prototype` and escape to parent `Function`). Instead,
        // shape the chain identically to real Chromium:
        // `child_proxy -> child_proto (Window.prototype) -> named_proxy (WindowProperties
        // over bridge) -> et_proto (EventTarget.prototype mirror) -> child Object.prototype`.
        let install_fwd =
            |sc: &mut v8::PinScope<'_, '_>, dst: Local<'_, v8::Object>, names: &[&str]| {
                for &mname in names {
                    let Some(orig_fn) = prop_fn(sc, win, mname) else {
                        continue;
                    };
                    let len = prop_i32(sc, orig_fn.into(), "length").unwrap_or(0);
                    let name_v = v8_str(sc, mname);
                    let tmpl = v8::FunctionTemplate::builder_raw(cb_child_method_forward)
                        .data(orig_fn.into())
                        .length(len)
                        .constructor_behavior(v8::ConstructorBehavior::Throw)
                        .build(sc);
                    tmpl.remove_prototype();
                    if let Some(f) = tmpl.get_function(sc) {
                        f.set_name(name_v);
                        crate::webidl::core::bootstrap::mark_native_direct(sc, f.into(), None);
                        let _ = dst.define_own_property(
                            sc,
                            name_v.into(),
                            f.into(),
                            PropertyAttribute::NONE,
                        );
                    }
                }
            };
        let child_proto = v8::Object::new(cscope);
        let child_et_proto = if is_xo_or_sb {
            let et = prop_obj(cscope, top_global, "EventTarget")
                .and_then(|c| prop_obj(cscope, c, "prototype"))
                .map(|hp| {
                    let cp = super::iframe_proto::win_child_proto(cscope, top_global, win, hp);
                    if let Some(cop) = child_obj_proto {
                        let _ = cp.set_prototype(cscope, cop);
                    }
                    cp
                })
                .unwrap_or_else(|| {
                    let o = v8::Object::new(cscope);
                    install_fwd(
                        cscope,
                        o,
                        &[
                            "addEventListener",
                            "removeEventListener",
                            "dispatchEvent",
                            "when",
                        ],
                    );
                    o
                });
            Some(et)
        } else {
            let _ = child_proto.set_prototype(cscope, win.into());
            None
        };
        install_fwd(cscope, child_proto, CHILD_BOUND_METHODS);

        // Link the child context's global object prototype through a thin
        // WindowProperties Proxy so fresh V8 intrinsics and author globals
        // remain own properties of the child context while HTML §7.3.3 named
        // ID access (`target`, `window.target`) resolves elements inside the
        // iframe's own document.
        let named_handler = v8::Object::new(cscope);
        let f_ng = v8::FunctionTemplate::builder_raw(super::iframe_proxy::cb_child_named_get)
            .data(win.into())
            .build(cscope)
            .get_function(cscope);
        let f_nh = v8::FunctionTemplate::builder_raw(super::iframe_proxy::cb_child_named_has)
            .data(win.into())
            .build(cscope)
            .get_function(cscope);
        if let Some(et_proto) = child_et_proto {
            super::iframe_xo_parity::set_to_string_tag(cscope, child_proto, "Window");
            super::iframe_xo_parity::install_child_window_iface(cscope, child_proxy, child_proto);
            let bridge_opt =
                super::iframe_xo_isolation::build_xo_child_proto_bridge(cscope, win, et_proto);
            let under_win: Local<v8::Value> =
                if let (Some(ng), Some(nh), Some(bridge)) = (f_ng, f_nh, bridge_opt) {
                    set_prop(cscope, named_handler, "get", ng.into());
                    set_prop(cscope, named_handler, "has", nh.into());
                    v8::Proxy::new(cscope, bridge.into(), named_handler)
                        .map(Into::into)
                        .unwrap_or_else(|| bridge.into())
                } else if let Some(bridge) = bridge_opt {
                    bridge.into()
                } else {
                    et_proto.into()
                };
            let _ = child_proto.set_prototype(cscope, under_win);
            let _ = child_proxy.set_prototype(cscope, child_proto.into());
        } else if let (Some(ng), Some(nh)) = (f_ng, f_nh) {
            set_prop(cscope, named_handler, "get", ng.into());
            set_prop(cscope, named_handler, "has", nh.into());
            if let Some(named_proxy) = v8::Proxy::new(cscope, child_proto, named_handler) {
                let _ = child_proxy.set_prototype(cscope, named_proxy.into());
            } else {
                let _ = child_proxy.set_prototype(cscope, child_proto.into());
            }
        } else {
            let _ = child_proxy.set_prototype(cscope, child_proto.into());
        }
        crate::dom_wrapper::mark_child_iframes_present(cscope);
        priv_set(cscope, child_proxy, PRIV_IFRAME_CHILD_WIN, win.into());
        priv_set(
            cscope,
            child_proxy,
            PRIV_IFRAME_CHILD_TOP_GLOBAL,
            top_global.into(),
        );
        iframe_fast_register_child_global(
            cscope,
            ctx_id,
            top_global,
            child_proxy,
            win,
            is_xo_or_sb,
        );

        // Define `window` as [LegacyUnforgeable] (non-writable, non-configurable)
        // and `self`/`frames` as replaceable aliases directly on the child global
        // proxy so `this === window && window === self && window === globalThis &&
        // frames === window` holds natively inside the child context.
        let win_k = v8_str(cscope, "window");
        let _ = child_proxy.define_own_property(
            cscope,
            win_k.into(),
            child_proxy.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
        );
        for alias in ["self", "frames"] {
            let k = v8_str(cscope, alias);
            let _ = child_proxy.define_own_property(
                cscope,
                k.into(),
                child_proxy.into(),
                PropertyAttribute::NONE,
            );
        }
        // Mirror `name` and `[PutForwards=href]` `location` accessors directly onto
        // `child_proxy` backed by `win`'s private slots so reads/writes from inside
        // the child context and via `iframe.contentWindow` stay 100% synchronized
        // and `location = url` triggers navigation instead of shadowing.
        super::iframe_win::install_window_name_accessor(cscope, top_global, child_proxy, win);
        super::iframe_win::install_window_location_accessor(cscope, top_global, child_proxy, win);

        // Install child-realm `Intl` / `Date` timezone+locale persona proxies so
        // both same-origin and cross-origin iframes observe the configured
        // locale/timezone with authentic `[native code]` strings and zero
        // parent-realm leaks.
        crate::webidl::perf::intl_date::install_intl_date_persona(cscope, child_proxy);

        // For cross-origin or opaque-sandboxed iframes, install fresh Chrome-
        // shaped child-realm `navigator`, `screen`, `visualViewport`, `console`,
        // `chrome`, `crypto`, `performance`, `location`, and `history` wrappers
        // directly on `child_proxy` so `*.constructor.constructor` stays strictly
        // inside `child_ctx` and cannot reach parent `Function`.
        if let Some(et_proto) = child_et_proto {
            let is_sb_opaque = super::iframe_nav::frame_el_of_win(cscope, win).is_some_and(|fe| {
                super::iframe_nav::is_sandboxed_opaque(cscope, fe)
                    || get_prop(cscope, win, "origin")
                        .is_some_and(|v| v.to_rust_string_lossy(cscope) == "null")
            });
            super::iframe_xo_globals::install_isolated_child_globals(
                cscope,
                top_global,
                child_proxy,
                win,
                et_proto,
                is_sb_opaque,
            );
            super::iframe_xo_parity::install_child_viewport_accessors(cscope, child_proxy, win);
        }
        // Install child-realm `PerformanceObserver` so `supportedEntryTypes`
        // returns a frozen Array from this iframe's realm.
        crate::webidl::perf::perf_observer::install_child_perf_observer(
            cscope,
            top_global,
            child_proxy,
        );
        // Install child-realm Streams & QueuingStrategy constructors directly
        // inside `child_ctx` so their `Function.prototype`, `Promise`, `Object`,
        // and `TypeError` intrinsics belong to this iframe's realm.
        crate::webidl::streams::streams_core::install_streams_on(cscope, top_global, child_proxy);
        // Snapshot pristine event constructors + `dispatchEvent` + value setters
        // for the child iframe realm so native keyboard/mouse/input synthesis
        // constructs events in the iframe's own realm and ignores author poisoning.
        crate::webidl::core::v8_util::snapshot_input_natives(cscope, child_proxy);
        if let Some(nat) =
            crate::webidl::core::v8_util::priv_get(cscope, child_proxy, b"diting#g:inputNatives")
        {
            crate::webidl::core::v8_util::priv_set(cscope, win, b"diting#g:inputNatives", nat);
        }
        // Preserve direct `eval()` on `child_proxy`, while providing an
        // incumbent-preserving indirect `eval` wrapper for cross-realm
        // `iframe.contentWindow.eval(...)` calls through `cb_xo_win_trap`.
        if let Some(orig_eval) = prop_fn(cscope, child_proxy, "eval") {
            priv_set(cscope, child_proxy, PRIV_ORIG_CHILD_EVAL, orig_eval.into());
            let ed = v8::Array::new(cscope, 3);
            ed.set_index(cscope, 0, orig_eval.into());
            ed.set_index(cscope, 1, top_global.into());
            ed.set_index(cscope, 2, win.into());
            if let Some(ef) = crate::webidl::finalize::finalize_window::make_native_fn(
                cscope,
                cb_child_incumbent_eval,
                "eval",
                1,
                Some(ed.into()),
            ) {
                priv_set(cscope, child_proxy, PRIV_INCUMBENT_CHILD_EVAL, ef.into());
            }
        }
        // Track `Proxy.revocable` instances created in this child realm so even
        // after `revoke()`, WebIDL callbacks (`EventListener`, `NodeFilter`)
        // still throw `TypeError` in this child realm.
        if let Some(proxy_ctor) = prop_obj(cscope, child_proxy, "Proxy")
            && let Some(orig_rev) = prop_fn(cscope, proxy_ctor, "revocable")
        {
            let d = v8::Array::new(cscope, 3);
            d.set_index(cscope, 0, orig_rev.into());
            d.set_index(cscope, 1, top_global.into());
            d.set_index(cscope, 2, win.into());
            if let Some(wf) = crate::webidl::finalize::finalize_window::make_native_fn(
                cscope,
                cb_child_proxy_revocable,
                "revocable",
                2,
                Some(d.into()),
            ) {
                let rk = v8_str(cscope, "revocable");
                let _ = proxy_ctor.define_own_property(
                    cscope,
                    rk.into(),
                    wf.into(),
                    PropertyAttribute::DONT_ENUM,
                );
            }
        }
        super::iframe_xo_parity::install_child_touch_handlers(cscope, top_global, child_proxy, win);
        super::iframe_proto::reparent_child_root_protos(
            cscope,
            top_global,
            win,
            child_obj_proto,
            child_err_proto,
        );
        if is_xo_or_sb {
            super::iframe_xo_wrap::wrap_existing_xo_child_protos(cscope, win);
        }
    }

    {
        let mut borrow = reg.borrow_mut();
        borrow.contexts.insert(ctx_id, child_ctx_g);
    }
    let id_v: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, ctx_id).into();
    priv_set(scope, win, PRIV_IFRAME_CTX_ID, id_v);
    ce_store::stamp_iframe_ce_ctx(scope, win, ctx_id);
    existing_child_context_for_win(scope, win)
}

/// Get or lazily create the child `v8::Context` global proxy (`JSGlobalProxy`)
/// for `_IframeWindow` `win`.
pub(crate) fn child_global_for_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let ctx = ensure_child_context_for_win(scope, parent_global, win)?;
    Some(ctx.global(scope))
}

/// Compile and execute a classic `<script>` natively inside the iframe's child
/// `v8::Context` (no `with(__scope)`, no `new Function`, no regex hoisting).
pub(crate) fn exec_script_in_child<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    code_str: &str,
    script_url: Option<&str>,
) -> Option<Local<'s, v8::Value>> {
    exec_script_in_child_with_options(scope, parent_global, win, code_str, script_url, None)
}

pub(crate) fn exec_script_in_child_with_options<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    code_str: &str,
    script_url: Option<&str>,
    host_opts: Option<&diting_runtime::modules::ScriptHostOptions>,
) -> Option<Local<'s, v8::Value>> {
    if code_str.trim().is_empty() {
        return None;
    }
    let origin_str = script_url
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            crate::webidl::fetch::blob_form::get_prop(scope, win, "_url")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            host_opts
                .filter(|o| !o.opaque_base && !o.base_url.is_empty())
                .map(|o| o.base_url.clone())
        })
        .unwrap_or_default();
    let eff_opts =
        host_opts
            .cloned()
            .unwrap_or_else(|| diting_runtime::modules::ScriptHostOptions {
                base_url: origin_str.clone(),
                credentials: "same-origin".to_string(),
                ..Default::default()
            });
    run_in_child_ctx(scope, parent_global, win, |tc, _child_proxy, win, is_xo| {
        let src = super::iframe_html::v8_str_fast_utf8(tc, code_str)?;
        let name = v8_str(tc, &origin_str);
        let opts_v8 = eff_opts.to_v8(tc);
        let origin = v8::ScriptOrigin::new(
            tc,
            name.into(),
            0,
            0,
            !eff_opts.opaque_base,
            -1,
            None,
            false,
            false,
            false,
            Some(opts_v8),
        );
        let (script, pending_cache) =
            diting_runtime::vm::code_cache::compile_classic_cached_deferred_store(
                tc,
                code_str,
                src,
                Some(&origin),
            )?;
        let sid = script.script_id();
        crate::document::register_script_id_options(tc, sid, eff_opts.clone());
        if let Some(cid) = ctx_id_of_win(tc, win)
            && let Some(reg) = iframe_ctx_reg(tc)
        {
            reg.borrow_mut()
                .script_ids
                .entry(cid)
                .or_default()
                .push(sid);
        }
        if is_xo {
            crate::realm_state::record_xo_child_script_id(tc, sid);
        }
        let res = script.run(tc);
        if let Some(pending) = pending_cache
            && res.is_some()
            && !tc.is_execution_terminating()
        {
            diting_runtime::vm::code_cache::store_classic_code_cache_after_run(tc, script, pending);
        }
        res
    })
}

fn run_in_child_ctx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    f: impl FnOnce(
        &mut v8::PinScope<'s, '_>,
        Local<'s, v8::Object>,
        Local<'s, v8::Object>,
        bool,
    ) -> Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let win = unwrap_iframe_win(scope, Local::new(scope, win));
    let top_global = top_global_for_child_global(scope, parent_global)
        .unwrap_or_else(|| Local::new(scope, parent_global));
    let child_ctx = ensure_child_context_for_win(scope, top_global, win)?;
    let is_xo = is_win_xo_or_sb(scope, win);
    let saved_inc = super::iframe_nav::swap_incumbent_window(scope, top_global, win.into());
    let (res, caught_exc, terminated) = {
        let _xo_guard = crate::realm_state::enter_xo_child_guard(scope, is_xo);
        let cscope = &mut v8::ContextScope::new(scope, child_ctx);
        v8::tc_scope!(let tc, cscope);
        let child_proxy = child_ctx.global(tc);
        let r = f(tc, child_proxy, win, is_xo);
        let term = tc.has_terminated() || tc.is_execution_terminating();
        let ex = if term {
            if tc.has_caught() {
                let _ = tc.rethrow();
            }
            None
        } else if tc.has_caught() {
            let e = tc.exception();
            diting_runtime::tc_reset_safe!(tc);
            e
        } else {
            None
        };
        (r, ex, term)
    };
    if !terminated {
        super::iframe_nav::restore_incumbent_window(scope, top_global, saved_inc);
        if let Some(ex) = caught_exc {
            scope.throw_exception(ex);
        }
    }
    res
}

/// Evaluate `code` via the iframe child `v8::Context`'s native `eval` (handles
/// strings, non-strings, `TrustedScript`, and CSP/Trusted Types natively).
pub(crate) fn eval_in_child<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    code: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    run_in_child_ctx(scope, parent_global, win, |tc, child_proxy, _, _| {
        prop_fn(tc, child_proxy, "eval").and_then(|ef| ef.call(tc, child_proxy.into(), &[code]))
    })
}

/// Construct a function via the iframe child `v8::Context`'s `Function`
/// constructor (preserving child realm intrinsics, Trusted Types, and CSP).
pub(crate) fn construct_function_in_child<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    fn_args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    run_in_child_ctx(scope, parent_global, win, |tc, child_proxy, _, _| {
        prop_fn(tc, child_proxy, "Function")
            .and_then(|fc| fc.new_instance(tc, fn_args))
            .map(Local::<v8::Value>::from)
    })
}

#[rustfmt::skip]
fn is_mirror_skip(name: &str) -> bool {
    name.starts_with('_')
        || matches!(
            name,
            "window" | "self" | "globalThis" | "document" | "location" | "top" | "parent"
            | "frames" | "frameElement" | "opener" | "closed" | "length" | "name" | "navigator"
            | "history" | "performance" | "screen" | "console" | "addEventListener"
            | "removeEventListener" | "dispatchEvent" | "when" | "Object" | "Array" | "Function"
            | "String" | "Number" | "Boolean" | "Symbol" | "BigInt" | "Math" | "Date" | "RegExp"
            | "Error" | "TypeError" | "RangeError" | "SyntaxError" | "ReferenceError" | "URIError"
            | "EvalError" | "Promise" | "Proxy" | "Reflect" | "Map" | "Set" | "WeakMap" | "WeakSet"
            | "JSON" | "Intl" | "ArrayBuffer" | "SharedArrayBuffer" | "DataView" | "Uint8Array"
            | "Int8Array" | "Uint16Array" | "Int16Array" | "Uint32Array" | "Int32Array"
            | "Float32Array" | "Float64Array" | "Uint8ClampedArray" | "BigInt64Array"
            | "BigUint64Array" | "eval" | "isFinite" | "isNaN" | "parseFloat" | "parseInt"
            | "decodeURI" | "decodeURIComponent" | "encodeURI" | "encodeURIComponent" | "escape"
            | "unescape" | "undefined" | "NaN" | "Infinity" | "global"
        )
}

/// Copy user-defined own properties from `win`'s child `v8::Context` global
/// onto `win` before disposing the child context on iframe detachment so
/// parent references to the detached `WindowProxy` can still read expando
/// properties without keeping the disposed `v8::Context` alive.
pub(crate) fn snapshot_user_props_before_dispose(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) {
    let win = unwrap_iframe_win(scope, Local::new(scope, win));
    let Some(child_ctx) = existing_child_context_for_win(scope, win) else {
        return;
    };
    let child_g = child_ctx.global(scope);
    let Some(names) = child_g.get_own_property_names(scope, Default::default()) else {
        return;
    };
    let n = names.length().min(256);
    let mut name_buf = [0u8; 64];
    for i in 0..n {
        let Some(ks) = names
            .get_index(scope, i)
            .and_then(|k| Local::<v8::String>::try_from(k).ok())
        else {
            continue;
        };
        if win.has_own_property(scope, ks.into()) == Some(true) {
            continue;
        }
        let owned;
        let name: &str = match crate::dom_wrapper::v8_str_ascii_fast(scope, ks, &mut name_buf) {
            Some(s) => s,
            None => {
                owned = ks.to_rust_string_lossy(scope);
                &owned
            }
        };
        if is_mirror_skip(name) {
            continue;
        }
        v8::tc_scope!(let tc, scope);
        if let Some(val) = child_g.get(tc, ks.into())
            && !tc.has_caught()
        {
            let _ = win.set(tc, ks.into(), val);
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

/// Credit newly unloaded orphan DOM nodes toward the iframe GC pressure budget.
pub(super) fn note_disposed_iframe_dom_nodes(scope: &v8::PinScope<'_, '_>, count: usize) {
    if let Some(reg) = iframe_ctx_reg(scope) {
        let mut borrow = reg.borrow_mut();
        borrow.gc.disposed_dom_nodes = borrow.gc.disposed_dom_nodes.saturating_add(count);
        borrow.gc.last_disposed_nodes = borrow.gc.last_disposed_nodes.saturating_add(count);
    }
}

pub(crate) use super::iframe_cleanup_extra::run_iframe_gc_pressure;

unsafe extern "C" fn normal_gc_prologue_cb(
    mut iso: v8::UnsafeRawIsolatePtr,
    _: v8::GCType,
    _: v8::GCCallbackFlags,
    data: *mut std::ffi::c_void,
) {
    if data.is_null() {
        return;
    }
    // SAFETY: `data` points to the live stack `(i64, bool)` on this isolate thread.
    let (probe, ran) = unsafe { &mut *(data as *mut (i64, bool)) };
    if !std::mem::replace(ran, true) {
        unsafe { v8::Isolate::ref_from_raw_isolate_ptr_mut(&mut iso) }
            .adjust_amount_of_external_allocated_memory(-*probe);
    }
}

/// Trigger one normal (non-reducing) Mark-Compact GC via public V8 APIs without
/// `--expose-gc`, `MemoryPressureLevel`, or `low_memory_notification`, preserving
/// V8's `CompilationCache` and JIT code. The probe is undone inside the MC prologue.
pub(super) fn trigger_normal_major_gc(scope: &mut v8::PinScope<'_, '_>) -> bool {
    let probe = (scope.get_heap_statistics().heap_size_limit() as u64)
        .saturating_mul(2)
        .saturating_add(64 * 1024 * 1024)
        .min(31 * 1024 * 1024 * 1024) as i64;
    let mut st = (probe, false);
    let data = (&mut st as *mut (i64, bool)).cast::<std::ffi::c_void>();
    scope.add_gc_prologue_callback(
        normal_gc_prologue_cb,
        data,
        v8::GCType::kGCTypeMarkSweepCompact,
    );
    scope.adjust_amount_of_external_allocated_memory(probe);
    scope.remove_gc_prologue_callback(normal_gc_prologue_cb, data);
    if !st.1 {
        scope.adjust_amount_of_external_allocated_memory(-probe);
    }
    st.1
}

/// Deterministically clear all V8 slots and dispose the child `v8::Context`
/// owned by `_IframeWindow` `win` and any nested child iframes (called on
/// navigation replacement and iframe detachment).
pub(crate) fn dispose_for_win(scope: &mut v8::PinScope<'_, '_>, win: Local<'_, v8::Object>) {
    let sp = {
        v8::scope!(let inner, scope);
        dispose_for_win_depth(inner, win, 0, None)
    };
    if sp {
        run_iframe_gc_pressure(scope);
    }
}

fn dispose_for_win_depth(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
    depth: u8,
    already_cleaned_doc: Option<Local<'_, v8::Object>>,
) -> bool {
    if depth >= 16 {
        return false;
    }
    let mut should_pressure = false;
    let win = unwrap_iframe_win(scope, Local::new(scope, win));
    let child_len = prop_u32(scope, win, "length").unwrap_or(0).min(256);
    for i in 0..child_len {
        if let Some(child_face) = win.get_index(scope, i).and_then(as_obj) {
            let child_win = unwrap_iframe_win(scope, child_face);
            if !child_win.strict_equals(win.into()) {
                should_pressure |= dispose_for_win_depth(scope, child_win, depth + 1, None);
            }
        }
    }
    let cur_g = scope.get_current_context().global(scope);
    let top_global = top_global_for_child_global(scope, cur_g).unwrap_or(cur_g);
    if let Some(doc) = prop_obj(scope, win, "document") {
        if !already_cleaned_doc.is_some_and(|cd| cd.strict_equals(doc.into())) {
            super::iframe_proto::cleanup_unloaded_iframe_doc(scope, doc);
        }
    } else {
        super::iframe_cleanup::cleanup_iframe_runtime(scope, top_global, Some(win), None, None);
    }
    // Fallback unregistration if any nested frames remained on `__ditingFrames`.
    super::iframe_cleanup::cleanup_nested_frame_regs(scope, top_global, Some(win));
    let tv = v8::Boolean::new(scope, true);
    priv_set(scope, win, PRIV_IFRAME_DISPOSED, tv.into());
    super::iframe_proto::clear_child_proto_map(scope, win);
    for slot in [b"diting#g:inputNatives" as &[u8], b"diting#xoFnCache"] {
        let pk = priv_key_bytes(scope, slot);
        let _ = win.delete_private(scope, pk);
    }
    ce_store::purge_iframe_ce_for_win(scope, win);
    let Some(id) = ctx_id_of_win(scope, win) else {
        return should_pressure;
    };
    let pk = priv_key_bytes(scope, PRIV_IFRAME_CTX_ID);
    let _ = win.delete_private(scope, pk);
    if let Some(reg) = iframe_ctx_reg(scope) {
        should_pressure |= reg.borrow_mut().dispose_id(scope, id);
    }
    should_pressure
}

webidl_cb!(fn cb_deferred_dispose_win(scope, args) -> Option<()> {
    let win = as_obj(args.data())?;
    dispose_for_win(scope, win);
});

/// Dispose `win`'s child context without triggering GC directly; returns `true`
/// if the caller should invoke [`run_iframe_gc_pressure`] after its scope drops.
pub(crate) fn dispose_for_win_safe_no_gc(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> bool {
    dispose_for_win_safe_no_gc_ex(scope, win, None)
}

pub(crate) fn dispose_for_win_safe_no_gc_ex(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
    already_cleaned_doc: Option<Local<'_, v8::Object>>,
) -> bool {
    let win = unwrap_iframe_win(scope, Local::new(scope, win));
    let cur_g = scope.get_current_context().global(scope);
    let is_active = existing_child_context_for_win(scope, win)
        .is_some_and(|c| c.global(scope).strict_equals(cur_g.into()));
    if is_active
        && let Some(cb) = crate::webidl::finalize::finalize_window::make_native_fn(
            scope,
            cb_deferred_dispose_win,
            "",
            0,
            Some(win.into()),
        )
    {
        diting_runtime::vm::enqueue_current_microtask(scope, cb);
        return false;
    }
    dispose_for_win_depth(scope, win, 0, already_cleaned_doc)
}

/// Dispose `win`'s child context, deferring if currently entered on the stack.
pub(crate) fn dispose_for_win_safe(scope: &mut v8::PinScope<'_, '_>, win: Local<'_, v8::Object>) {
    let sp = {
        v8::scope!(let inner, scope);
        dispose_for_win_safe_no_gc(inner, win)
    };
    if sp {
        run_iframe_gc_pressure(scope);
    }
}

/// Resolve an attached iframe element `nid` to its real child `v8::Context`,
/// enter that context with the incumbent window set to the iframe's backing
/// window, run `f`, and immediately restore the incumbent window before return.
///
/// Returns `None` if `nid` is missing, detached, not an iframe, or its content
/// window/document cannot be materialized.
pub(crate) fn with_iframe_child_context<R>(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R,
) -> Option<R> {
    let global = scope.get_current_context().global(scope);
    let el = {
        v8::tc_scope!(let tc, scope);
        let el = as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
            tc, global, nid,
        ))?;
        if !prop_bool(tc, el, "isConnected") || tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
            return None;
        }
        el
    };
    let win = {
        v8::tc_scope!(let tc, scope);
        let has_doc = crate::webidl::fetch::blob_form::get_prop(tc, el, "_iframeDoc")
            .filter(|v| v.boolean_value(tc))
            .or_else(|| {
                crate::webidl::fetch::blob_form::get_prop(tc, el, "contentDocument")
                    .filter(|v| v.boolean_value(tc))
            })
            .is_some();
        let raw_win = crate::webidl::fetch::blob_form::get_prop(tc, el, "_iframeWin")
            .and_then(as_obj)
            .or_else(|| {
                let _ = crate::webidl::fetch::blob_form::get_prop(tc, el, "contentWindow");
                crate::webidl::fetch::blob_form::get_prop(tc, el, "_iframeWin").and_then(as_obj)
            });
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
            return None;
        }
        if !has_doc {
            return None;
        }
        raw_win?
    };
    with_iframe_win_context(scope, global, win, false, f)
}

/// Run `f` inside `win`'s dedicated child iframe `v8::Context` with incumbent
/// window and cross-origin child guard armed. When `xo_only` is `true`, returns
/// `None` for same-origin iframes (letting callers keep their `__ditingWinSlot`
/// scope swap so top-realm listeners on same-origin child nodes observe
/// `document === f.contentDocument`), while always entering an isolated context
/// for cross-origin/sandboxed iframes.
pub(crate) fn with_iframe_win_context<R>(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    xo_only: bool,
    f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R,
) -> Option<R> {
    if !super::iframe_proxy::is_iframe_win_live(scope, win) {
        return None;
    }
    let is_xo = is_win_xo_or_sb(scope, win);
    if xo_only && !is_xo {
        return None;
    }
    let child_ctx = ensure_child_context_for_win(scope, top_global, win)?;
    let saved_inc = super::iframe_nav::swap_incumbent_window(scope, top_global, win.into());
    let out = {
        let _xo_guard = crate::realm_state::enter_xo_child_guard(scope, is_xo);
        let cscope = &mut v8::ContextScope::new(scope, child_ctx);
        f(cscope)
    };
    super::iframe_nav::restore_incumbent_window(scope, top_global, saved_inc);
    Some(out)
}

/// Count of live child iframe `v8::Context` instances in the current realm.
pub(crate) fn live_context_count(scope: &v8::PinScope<'_, '_>) -> usize {
    with_iframe_ctx_reg_ref(scope, |b| b.contexts.len()).unwrap_or(0)
}

pub(crate) use super::iframe_isolated::{cb_cdp_call_in_frame, cb_cdp_eval_in_frame};
