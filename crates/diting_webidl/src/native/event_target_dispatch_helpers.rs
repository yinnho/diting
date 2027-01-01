//! Pure helper functions split out of `event_target_dispatch.rs` to keep the
//! core DOM §2.9 dispatch state machine focused and well below the module cap.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::event::{S_CANCELABLE, S_PASSIVE, S_PREVENTED};
use super::event_target::{hook_fn, private, s};
use super::event_target_dispatch::{DispatchCtx, EventView};
use super::event_target_shadow::{FastEventPath, PathNodeMeta, ShadowScopeLink};
use crate::webidl::core::v8_util::{
    as_fn, as_obj, istr, priv_get_bool, prop_bool, prop_i32, prop_obj,
};
use crate::webidl::dom::event_hooks;
use crate::webidl::dom::events_handlers::{iframe_doc_is_fully_active, target_is_fully_active};
use crate::webidl::fetch::blob_form::get_prop;
use crate::webidl::iframe::iframe_context as ictx;
use v8::Local;

// ---------------------------------------------------------------------------
// Zero-TLS, zero-GlobalHandles active dispatch path & win.event depth
// ---------------------------------------------------------------------------

/// Largest positive 31-bit signed V8 Smi (`2^30 - 1`) so path tokens never
/// allocate a `HeapNumber` while avoiding 0-based slot reuse.
const MAX_ACTIVE_PATH_TOKEN: i32 = 0x3FFF_FFFF;
/// Negative sentinels appended to `ActiveDispatchPathEntry::nids` (all valid
/// DOM node IDs are `>= 0`) to reconstruct `[iframeDoc]` / `[iframeDoc, iframeWinProxy]`
/// lazily on `event.composedPath()` with ZERO `v8::Global` allocation.
const IFRAME_TAIL_DOC_ONLY_SENTINEL: i32 = -2;
const IFRAME_TAIL_DOC_AND_WIN_SENTINEL: i32 = -3;

use crate::realm_state::ActiveDispatchPathEntry;

/// Lazy tail representation for `event.composedPath()`, eliminating per-dispatch
/// `v8::Global<v8::Object>` (`GlobalHandles::Create`/`Release`) on both main-doc
/// and iframe DOM event dispatches.
#[derive(Clone, Copy)]
pub(super) enum LazyPathTail {
    None,
    MainGlobal,
    /// Reconstructs `[iframeDoc]` (and `[iframeWinProxy]` when `append_win`)
    /// lazily on demand when `event.composedPath()` is actually called.
    Iframe {
        root_nid: i32,
        el_nid: i32,
        append_win: bool,
    },
}

struct EventDispatchFastSlot {
    fallback_paths: RefCell<Vec<ActiveDispatchPathEntry>>,
    fallback_next_token: Cell<i32>,
    nid_pool: RefCell<Vec<Vec<i32>>>,
    win_ev_depth: Cell<u32>,
}

impl EventDispatchFastSlot {
    fn new() -> Self {
        Self {
            fallback_paths: RefCell::new(Vec::with_capacity(2)),
            fallback_next_token: Cell::new(1),
            nid_pool: RefCell::new(Vec::with_capacity(4)),
            win_ev_depth: Cell::new(0),
        }
    }
}

#[inline]
fn dispatch_fast_slot(scope: &mut v8::PinScope<'_, '_>) -> Rc<EventDispatchFastSlot> {
    if let Some(slot) = scope.get_slot::<Rc<EventDispatchFastSlot>>() {
        return Rc::clone(slot);
    }
    let rc = Rc::new(EventDispatchFastSlot::new());
    scope.set_slot(Rc::clone(&rc));
    rc
}

#[inline]
fn alloc_token_in(next: &Cell<i32>, stack: &[ActiveDispatchPathEntry]) -> i32 {
    let mut tok = next.get();
    loop {
        let candidate = if !(1..=MAX_ACTIVE_PATH_TOKEN).contains(&tok) {
            1
        } else {
            tok
        };
        tok = if candidate == MAX_ACTIVE_PATH_TOKEN {
            1
        } else {
            candidate + 1
        };
        if !stack.iter().any(|e| e.token == candidate) {
            next.set(tok);
            return candidate;
        }
    }
}

#[inline]
fn pop_entry_from(
    stack: &mut Vec<ActiveDispatchPathEntry>,
    tok: i32,
    nid_pool: Option<&RefCell<Vec<Vec<i32>>>>,
) {
    let removed = if stack.last().is_some_and(|e| e.token == tok) {
        stack.pop()
    } else {
        stack
            .iter()
            .rposition(|e| e.token == tok)
            .map(|pos| stack.remove(pos))
    };
    if let Some(mut entry) = removed
        && let Some(pool_ref) = nid_pool
        && entry.nids.capacity() > 0
        && entry.nids.capacity() <= 256
    {
        let mut pool = pool_ref.borrow_mut();
        if pool.len() < 4 {
            entry.nids.clear();
            pool.push(entry.nids);
        }
    }
}

pub(super) struct ActivePathGuard {
    token: i32,
    isolate_addr: usize,
    used_realm: bool,
    slot: Option<Rc<EventDispatchFastSlot>>,
}

impl ActivePathGuard {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn push(
        scope: &mut v8::PinScope<'_, '_>,
        first_override: Option<Local<'_, v8::Object>>,
        nids: Vec<i32>,
        append_global: bool,
        tail: &[Local<'_, v8::Object>],
    ) -> (Self, i32) {
        let lazy_tail = if tail.is_empty() {
            if append_global {
                Some(LazyPathTail::MainGlobal)
            } else {
                Some(LazyPathTail::None)
            }
        } else {
            None
        };
        Self::push_fast(scope, first_override, &nids, lazy_tail, tail)
    }

    pub(super) fn push_fast(
        scope: &mut v8::PinScope<'_, '_>,
        first_override: Option<Local<'_, v8::Object>>,
        nids: &[i32],
        lazy_tail: Option<LazyPathTail>,
        tail: &[Local<'_, v8::Object>],
    ) -> (Self, i32) {
        let fo_g = first_override.map(|o| v8::Global::new(scope, o));
        let (append_global, iframe_tail, tail_g) = match lazy_tail {
            Some(LazyPathTail::None) => (false, None, Vec::new()),
            Some(LazyPathTail::MainGlobal) => (true, None, Vec::new()),
            Some(LazyPathTail::Iframe {
                root_nid,
                el_nid,
                append_win,
            }) => (false, Some((root_nid, el_nid, append_win)), Vec::new()),
            None => (
                false,
                None,
                tail.iter().map(|o| v8::Global::new(scope, *o)).collect(),
            ),
        };
        let extra = if iframe_tail.is_some() { 3 } else { 0 };
        let need_len = nids.len() + extra;
        let slot_for_pool = scope.get_slot::<Rc<EventDispatchFastSlot>>().cloned();
        let mut stored_nids = if need_len == 0 {
            Vec::new()
        } else if let Some(ref s) = slot_for_pool
            && let Some(mut recycled) = s.nid_pool.borrow_mut().pop()
        {
            recycled.clear();
            recycled.extend_from_slice(nids);
            recycled
        } else {
            let mut v = Vec::with_capacity(need_len);
            v.extend_from_slice(nids);
            v
        };
        if let Some((root_nid, el_nid, append_win)) = iframe_tail {
            let sentinel = if append_win {
                IFRAME_TAIL_DOC_AND_WIN_SENTINEL
            } else {
                IFRAME_TAIL_DOC_ONLY_SENTINEL
            };
            stored_nids.push(sentinel);
            stored_nids.push(root_nid);
            stored_nids.push(el_nid);
        }
        let entry = ActiveDispatchPathEntry {
            token: 0,
            first_override: fo_g,
            nids: stored_nids,
            append_global,
            tail: tail_g,
        };
        if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
            let rp = fp.realm_state.get();
            if !rp.is_null() {
                // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
                let st = unsafe { &*rp };
                let mut stack = st.active_dispatch_paths.borrow_mut();
                let tok = alloc_token_in(&st.next_active_path_token, &stack);
                let mut entry = entry;
                entry.token = tok;
                stack.push(entry);
                let addr = diting_runtime::isolate_identity(scope);
                return (
                    Self {
                        token: tok,
                        isolate_addr: addr,
                        used_realm: true,
                        slot: slot_for_pool,
                    },
                    tok,
                );
            }
        }
        let slot = slot_for_pool.unwrap_or_else(|| dispatch_fast_slot(scope));
        let tok = {
            let mut stack = slot.fallback_paths.borrow_mut();
            let tok = alloc_token_in(&slot.fallback_next_token, &stack);
            let mut entry = entry;
            entry.token = tok;
            stack.push(entry);
            tok
        };
        (
            Self {
                token: tok,
                isolate_addr: 0,
                used_realm: false,
                slot: Some(slot),
            },
            tok,
        )
    }

    #[inline(always)]
    pub(super) fn finish(mut self, scope: &v8::Isolate) {
        let tok = self.token;
        self.token = 0;
        if tok <= 0 {
            return;
        }
        let pool = self.slot.as_deref().map(|s| &s.nid_pool);
        if self.used_realm {
            if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
                let rp = fp.realm_state.get();
                if !rp.is_null() {
                    // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
                    let st = unsafe { &*rp };
                    pop_entry_from(&mut st.active_dispatch_paths.borrow_mut(), tok, pool);
                    return;
                }
            }
            let _ = crate::realm_state::with_active_realm_addr(self.isolate_addr, |st| {
                pop_entry_from(&mut st.active_dispatch_paths.borrow_mut(), tok, pool);
            });
        } else if let Some(ref s) = self.slot {
            pop_entry_from(&mut s.fallback_paths.borrow_mut(), tok, pool);
        }
    }
}

impl Drop for ActivePathGuard {
    fn drop(&mut self) {
        let tok = self.token;
        if tok > 0 {
            self.token = 0;
            let pool = self.slot.as_deref().map(|s| &s.nid_pool);
            if self.used_realm {
                let _ = crate::realm_state::with_active_realm_addr(self.isolate_addr, |st| {
                    pop_entry_from(&mut st.active_dispatch_paths.borrow_mut(), tok, pool);
                });
            } else if let Some(ref s) = self.slot {
                pop_entry_from(&mut s.fallback_paths.borrow_mut(), tok, pool);
            }
        }
    }
}

/// Materialize `event.composedPath()` on demand from an active non-shadow
/// dispatch token stored in `S_PATH`.
pub(crate) fn materialize_active_path<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    token: i32,
) -> Option<Local<'s, v8::Array>> {
    if token <= 0 {
        return None;
    }
    let extract = |stack: &[ActiveDispatchPathEntry]| {
        let entry = stack.iter().rev().find(|e| e.token == token)?;
        let fo = entry.first_override.as_ref().map(|g| Local::new(scope, g));
        let tail_l: Vec<Local<'s, v8::Object>> =
            entry.tail.iter().map(|g| Local::new(scope, g)).collect();
        Some((fo, entry.nids.clone(), entry.append_global, tail_l))
    };
    let found = if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope)
        && !fp.realm_state.get().is_null()
    {
        // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
        let st = unsafe { &*fp.realm_state.get() };
        extract(&st.active_dispatch_paths.borrow())
    } else {
        scope
            .get_slot::<Rc<EventDispatchFastSlot>>()
            .cloned()
            .and_then(|s| extract(&s.fallback_paths.borrow()))
    };
    let (first_override, mut nids, append_global, tail) = found?;
    let iframe_tail = if nids.len() >= 3
        && matches!(
            nids[nids.len() - 3],
            IFRAME_TAIL_DOC_ONLY_SENTINEL | IFRAME_TAIL_DOC_AND_WIN_SENTINEL
        ) {
        let el_nid = nids.pop().unwrap_or(-1);
        let root_nid = nids.pop().unwrap_or(-1);
        let sent = nids.pop().unwrap_or(0);
        Some((root_nid, el_nid, sent == IFRAME_TAIL_DOC_AND_WIN_SENTINEL))
    } else {
        None
    };
    let global = scope.get_current_context().global(scope);
    let extra = tail.len()
        + usize::from(append_global)
        + iframe_tail.map_or(0, |(_, _, w)| 1 + usize::from(w));
    let total = nids.len() + extra + usize::from(nids.is_empty() && first_override.is_some());
    let mut elems: Vec<Local<'s, v8::Value>> = Vec::with_capacity(total);
    if !nids.is_empty() {
        if let Some(fo) = first_override {
            elems.push(fo.into());
        } else if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, nids[0]) {
            elems.push(hit.into());
        } else {
            elems.push(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                scope, global, nids[0],
            ));
        }
        for &nid in &nids[1..] {
            if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, nid) {
                elems.push(hit.into());
            } else {
                elems.push(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                    scope, global, nid,
                ));
            }
        }
    } else if let Some(fo) = first_override {
        elems.push(fo.into());
    }
    if let Some((root_nid, el_nid, append_win)) = iframe_tail {
        let el_opt = (el_nid >= 0)
            .then(|| crate::dom_wrapper::wrapper_get_fast(scope, el_nid))
            .flatten();
        let od_opt =
            crate::dom_wrapper::iframe_fast_doc_for_root_nid(scope, root_nid).or_else(|| {
                el_opt.and_then(|el| {
                    crate::webidl::core::v8_util::priv_get_obj(scope, el, b"diting#iframeDoc")
                        .or_else(|| prop_obj(scope, el, "contentDocument"))
                })
            });
        if let Some(od) = od_opt {
            elems.push(od.into());
            if append_win {
                let el_resolved = el_opt
                    .or_else(|| crate::dom_wrapper::iframe_fast_doc_iframe_el(scope, od))
                    .or_else(|| {
                        crate::webidl::core::v8_util::priv_get_obj(scope, od, b"diting#iframeEl")
                    });
                let w_from_fast = crate::dom_wrapper::iframe_fast_doc_win(scope, od);
                let win_verified = w_from_fast.is_some();
                let w_opt = w_from_fast.or_else(|| {
                    el_resolved.and_then(|el| {
                        crate::webidl::core::v8_util::priv_get_obj(scope, el, b"diting#iframeWin")
                    })
                });
                if let (Some(el), Some(w)) = (el_resolved, w_opt) {
                    let et = fast_iframe_event_target(scope, global, el, od, w, win_verified);
                    if !et.strict_equals(global.into()) {
                        elems.push(et.into());
                    } else if let Some(dv) = prop_obj(scope, od, "defaultView")
                        && !dv.strict_equals(global.into())
                    {
                        elems.push(dv.into());
                    }
                } else if let Some(dv) = prop_obj(scope, od, "defaultView")
                    && !dv.strict_equals(global.into())
                {
                    elems.push(dv.into());
                }
            }
        }
    }
    for t in tail {
        elems.push(t.into());
    }
    if append_global {
        elems.push(global.into());
    }
    Some(v8::Array::new_with_elements(scope, &elems))
}

pub(super) fn stamp_caught_err_loc<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    err: Local<'a, v8::Value>,
    msg_opt: Option<Local<'a, v8::Message>>,
) {
    let (Ok(err_obj), Some(m)) = (Local::<v8::Object>::try_from(err), msg_opt) else {
        return;
    };
    let fk = private(scope, "diting#err_file");
    if err_obj
        .get_private(scope, fk)
        .is_some_and(|v| v.is_string() && v.boolean_value(scope))
    {
        return;
    }
    if let Some(res) = m
        .get_script_resource_name(scope)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s != "<anonymous>" && s != "undefined")
    {
        let fv = s(scope, &res);
        let _ = err_obj.set_private(scope, fk, fv.into());
    }
    let line = (m.get_line_number(scope).unwrap_or(1) as i32).max(1);
    let col = (m.get_start_column() as i32 + 1).max(1);
    let (lk, ck) = (
        private(scope, "diting#err_line"),
        private(scope, "diting#err_col"),
    );
    let _ = err_obj.set_private(scope, lk, v8::Integer::new(scope, line).into());
    let _ = err_obj.set_private(scope, ck, v8::Integer::new(scope, col).into());
}

#[inline]
pub(super) fn report_listener_exc<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    h: Option<Local<'a, v8::Object>>,
    native_hooks: bool,
    child_win: Option<Local<'a, v8::Object>>,
    exc: Local<'a, v8::Value>,
) {
    if let Some(cw) = child_win {
        crate::webidl::iframe::iframe_scripts::report_iframe_uncaught_error(scope, global, cw, exc);
    } else if native_hooks {
        crate::webidl::dom::event_hooks::eh_report_direct(scope, global, exc);
    } else {
        report(scope, h, exc);
    }
}

pub(super) type SavedInc<'a> = (
    Local<'a, v8::Private>,
    Local<'a, v8::Value>,
    Local<'a, v8::Value>,
);

#[inline]
pub(super) fn restore_incumbent_override<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    prev_inc: Option<SavedInc<'a>>,
) {
    if let Some((ipk, prev_prop, prev_cont)) = prev_inc {
        global.set_private(scope, ipk, prev_prop);
        scope.set_continuation_preserved_embedder_data(prev_cont);
    }
}

#[inline]
pub(super) fn push_incumbent_override<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    inc_priv: &mut Option<Local<'a, v8::Private>>,
    inc_override: Option<Local<'a, v8::Value>>,
) -> Option<SavedInc<'a>> {
    let inc = inc_override?;
    let ipk = *inc_priv.get_or_insert_with(|| {
        crate::realm_state::cached_extra_priv(scope, 8, b"diting#g:incumbentWindow")
    });
    let prev_prop = global
        .get_private(scope, ipk)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let prev_cont = scope.get_continuation_preserved_embedder_data();
    if prev_prop.strict_equals(inc) && prev_cont.strict_equals(inc) {
        return None;
    }
    if !prev_prop.strict_equals(inc) {
        global.set_private(scope, ipk, inc);
    }
    if !prev_cont.strict_equals(inc) {
        scope.set_continuation_preserved_embedder_data(inc);
    }
    Some((ipk, prev_prop, prev_cont))
}

pub(super) fn mql_owner_type_error<'a>(
    tc: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    target: Local<'a, v8::Object>,
    m: Local<'a, v8::String>,
) -> Option<Local<'a, v8::Value>> {
    let w = crate::webidl::core::v8_util::priv_get(tc, target, b"diting#mql:ownerWin")
        .and_then(as_obj)?;
    let raw_w = ictx::unwrap_iframe_win(tc, w);
    let g = ictx::existing_child_global_for_win(tc, raw_w)
        .or_else(|| ictx::child_global_for_win(tc, global, raw_w))
        .unwrap_or(w);
    let te = g.get(tc, istr(tc, b"TypeError").into()).and_then(as_fn)?;
    te.new_instance(tc, &[m.into()]).map(Into::into)
}

pub(super) fn report<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    h: Option<Local<'a, v8::Object>>,
    err: Local<'a, v8::Value>,
) {
    if let Some(h) = h
        && let Some(f) = hook_fn(scope, h, "report")
    {
        let u = v8::undefined(scope);
        f.call(scope, u.into(), &[err]);
    }
}

pub(super) fn activate_window_user_activation(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) {
    let (nav_k, ua_k, hba_k, ia_k, par_k, dvk) = (
        crate::realm_state::cached_ev_misc_key(scope, 2),
        crate::realm_state::cached_ev_misc_key(scope, 3),
        crate::realm_state::cached_ev_misc_key(scope, 4),
        crate::realm_state::cached_ev_misc_key(scope, 5),
        crate::realm_state::cached_ev_misc_key(scope, 6),
        crate::realm_state::cached_ev_misc_key(scope, 7),
    );
    let tr: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let mut cur: Option<Local<v8::Object>> =
        crate::webidl::iframe::iframe_scripts::node_owning_doc(scope, global, target)
            .and_then(|doc| doc.get(scope, dvk.into()))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or(Some(global));
    for _ in 0..32 {
        let Some(win) = cur else { break };
        if let Some(ua) = win
            .get(scope, nav_k.into())
            .and_then(as_obj)
            .and_then(|nav| nav.get(scope, ua_k.into()))
            .and_then(as_obj)
        {
            let _ = ua.set(scope, hba_k.into(), tr);
            let _ = ua.set(scope, ia_k.into(), tr);
        }
        if win.strict_equals(global.into()) {
            break;
        }
        let next = win
            .get(scope, par_k.into())
            .and_then(as_obj)
            .filter(|p| !p.strict_equals(win.into()));
        cur = next.or(Some(global));
    }
}

pub(super) fn is_error_event_obj(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    evo: Local<'_, v8::Object>,
) -> bool {
    let (ek, pk) = (istr(scope, b"ErrorEvent"), istr(scope, b"prototype"));
    let Some(ee_proto) = global
        .get(scope, ek.into())
        .and_then(as_obj)
        .and_then(|c| c.get(scope, pk.into()))
    else {
        return false;
    };
    let mut cur = evo.get_prototype(scope);
    for _ in 0..16 {
        let Some(p) = cur else { break };
        if crate::webidl::iframe::iframe_proto::proto_matches(scope, p, ee_proto) {
            return true;
        }
        cur = as_obj(p).and_then(|o| o.get_prototype(scope));
    }
    false
}

pub(super) fn call_on_error_5args<'s>(
    tc: &mut v8::PinScope<'s, '_>,
    handler: Local<'_, v8::Function>,
    target: Local<'_, v8::Object>,
    evo: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let empty: Local<v8::Value> = s(tc, "").into();
    let zero: Local<v8::Value> = v8::Integer::new(tc, 0).into();
    let nul: Local<v8::Value> = v8::null(tc).into();
    let get_or =
        |k: &[u8], def: Local<'s, v8::Value>| evo.get(tc, istr(tc, k).into()).unwrap_or(def);
    let args = [
        get_or(b"message", empty),
        get_or(b"filename", empty),
        get_or(b"lineno", zero),
        get_or(b"colno", zero),
        get_or(b"error", nul),
    ];
    handler.call(tc, target.into(), &args)
}

/// Per-dispatch coalesced `window.event` (`diting#current-event`) state.
///
/// Lazily initialized only when a listener actually executes, coalesced across
/// all listeners on the same window/visibility state, and restored once before
/// any host microtask checkpoint or at dispatch epilogue — eliminating redundant
/// `GetPrivate` / `SetPrivate` pairs across multi-listener bubble paths,
/// skipping `ev_win.get_private(cur_ev_priv)` completely on outermost (non-nested)
/// dispatches via `EventDispatchFastSlot::win_ev_depth`, and achieving zero
/// `GetPrivate`/`SetPrivate` calls for Shadow DOM listeners when `window.event`
/// is already `undefined`.
pub(super) struct ActiveWinEventGuard<'a> {
    cur_ev_priv: Local<'a, v8::Private>,
    depth_slot: Option<Rc<EventDispatchFastSlot>>,
    active: Option<(
        Local<'a, v8::Object>,
        Local<'a, v8::Value>,
        Local<'a, v8::Value>,
    )>,
}

impl<'a> ActiveWinEventGuard<'a> {
    #[inline]
    pub(super) fn new(cur_ev_priv: Local<'a, v8::Private>) -> Self {
        Self {
            cur_ev_priv,
            depth_slot: None,
            active: None,
        }
    }

    #[inline]
    pub(super) fn set_for_cb(
        &mut self,
        scope: &mut v8::PinScope<'a, '_>,
        ctx: DispatchCtx<'a, '_>,
        hide_win_event: bool,
        cb_iwin: Option<Local<'a, v8::Object>>,
        evo: Local<'a, v8::Object>,
    ) {
        let Some(ev_win) = cb_iwin.or_else(|| ctx.has_win_event.then_some(ctx.global)) else {
            return;
        };
        let next: Local<'a, v8::Value> = if hide_win_event {
            v8::undefined(scope).into()
        } else {
            evo.into()
        };
        if let Some((cur_win, saved_prev, active_val)) = self.active {
            if cur_win.strict_equals(ev_win.into()) {
                if !active_val.strict_equals(next) {
                    let _ = cur_win.set_private(scope, self.cur_ev_priv, next);
                    self.active = Some((cur_win, saved_prev, next));
                }
                return;
            }
            if !active_val.strict_equals(saved_prev) {
                let _ = cur_win.set_private(scope, self.cur_ev_priv, saved_prev);
            }
            if let Some(ref slot) = self.depth_slot {
                slot.win_ev_depth
                    .set(slot.win_ev_depth.get().saturating_sub(1));
            }
            self.active = None;
        }
        let slot = self
            .depth_slot
            .get_or_insert_with(|| dispatch_fast_slot(scope));
        let cur_depth = slot.win_ev_depth.get();
        let prev: Local<'a, v8::Value> = if cur_depth == 0 {
            v8::undefined(scope).into()
        } else {
            ev_win
                .get_private(scope, self.cur_ev_priv)
                .unwrap_or_else(|| v8::undefined(scope).into())
        };
        if !prev.strict_equals(next) {
            let _ = ev_win.set_private(scope, self.cur_ev_priv, next);
        }
        slot.win_ev_depth.set(cur_depth + 1);
        self.active = Some((ev_win, prev, next));
    }

    #[inline]
    pub(super) fn restore(&mut self, scope: &mut v8::PinScope<'_, '_>) {
        if let Some((ev_win, saved_prev, active_val)) = self.active.take() {
            if !active_val.strict_equals(saved_prev) {
                let _ = ev_win.set_private(scope, self.cur_ev_priv, saved_prev);
            }
            if let Some(ref slot) = self.depth_slot {
                slot.win_ev_depth
                    .set(slot.win_ev_depth.get().saturating_sub(1));
            }
        }
    }
}

impl Drop for ActiveWinEventGuard<'_> {
    fn drop(&mut self) {
        if self.active.take().is_some()
            && let Some(ref slot) = self.depth_slot
        {
            slot.win_ev_depth
                .set(slot.win_ev_depth.get().saturating_sub(1));
        }
    }
}

pub(super) type RealmEvInfo<'a> = ([Local<'a, v8::Private>; 4], bool, bool, Option<bool>);

/// Zero-TLS single-borrow resolution of hot per-realm event private keys and flags.
#[inline]
pub(super) fn fast_dispatch_realm_info<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
) -> RealmEvInfo<'a> {
    let mut fast_res = None;
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let rp = fp.realm_state.get();
        if !rp.is_null() {
            // SAFETY: `fp.alive` guarantees `WebidlRealmState` is live on this isolate.
            let st = unsafe { &*rp };
            let cache = st.ev_priv_cache.borrow();
            if let [Some(p0), Some(p1), Some(p2), Some(p3), _] = &*cache {
                let hflag = st.ev_hooks_is_native.get();
                let hooks_nat = if hflag >= 0 {
                    st.ev_hooks_global
                        .borrow()
                        .as_ref()
                        .is_some_and(|g| Local::new(scope, g).strict_equals(global.into()))
                        .then_some(hflag != 0)
                } else {
                    None
                };
                fast_res = Some((
                    [
                        Local::new(scope, p0),
                        Local::new(scope, p1),
                        Local::new(scope, p2),
                        Local::new(scope, p3),
                    ],
                    st.is_window_realm.get(),
                    st.has_stamped_incumbent.get(),
                    hooks_nat,
                ));
            }
        }
    }
    let (privs, win_cached, has_stamped, hooks_nat) = fast_res.unwrap_or_else(|| {
        let ps = [
            crate::realm_state::cached_ev_priv(scope, 0, b"diting#ev-state"),
            crate::realm_state::cached_ev_priv(scope, 1, b"diting#et-listeners"),
            crate::realm_state::cached_ev_priv(scope, 2, b"diting#event-hooks"),
            crate::realm_state::cached_ev_priv(scope, 3, b"diting#current-event"),
        ];
        let (wc, hs) = crate::realm_state::with_active_realm_ref(scope, |st| {
            (st.is_window_realm.get(), st.has_stamped_incumbent.get())
        })
        .unwrap_or((-1, true));
        let hn = crate::realm_state::cached_ev_hooks_is_native(scope, global);
        (ps, wc, hs, hn)
    });
    let has_win = if win_cached >= 0 {
        win_cached != 0
    } else {
        let wkey = istr(scope, b"Window");
        let has = global.has_own_property(scope, wkey.into()) == Some(true);
        let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
            st.is_window_realm.set(i8::from(has));
        });
        has
    };
    (privs, has_win, has_stamped, hooks_nat)
}

#[inline]
pub(super) fn resolve_parent_hook<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    h: Option<Local<'a, v8::Object>>,
    hooks_priv: Local<'a, v8::Private>,
) -> Option<Local<'a, v8::Function>> {
    let h_obj = h.or_else(|| global.get_private(scope, hooks_priv).and_then(as_obj))?;
    hook_fn(scope, h_obj, "parent")
}

#[inline]
pub(super) fn resolve_dispatch_hooks<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    hooks_priv: Local<'a, v8::Private>,
    hooks_is_native_opt: Option<bool>,
) -> (Option<Local<'a, v8::Object>>, bool) {
    match hooks_is_native_opt {
        Some(true) => (None, true),
        Some(false) => (
            global.get_private(scope, hooks_priv).and_then(as_obj),
            false,
        ),
        None => {
            let h = global.get_private(scope, hooks_priv).and_then(as_obj);
            let native = h.is_some_and(|ho| {
                crate::webidl::dom::event_hooks::is_native_event_hooks(scope, ho)
            });
            if h.is_some() {
                crate::realm_state::set_ev_hooks_is_native(scope, global, Some(native));
            }
            (if native { None } else { h }, native)
        }
    }
}

#[rustfmt::skip]
#[inline]
pub(super) fn inline_handler_key_fast(ty_s: &str) -> Option<Cow<'static, str>> {
    let k = match ty_s {
        "click" => "onclick", "dblclick" => "ondblclick",
        "mousedown" => "onmousedown", "mouseup" => "onmouseup", "mousemove" => "onmousemove",
        "mouseover" => "onmouseover", "mouseout" => "onmouseout",
        "mouseenter" => "onmouseenter", "mouseleave" => "onmouseleave",
        "pointerdown" => "onpointerdown", "pointerup" => "onpointerup", "pointermove" => "onpointermove",
        "input" => "oninput", "change" => "onchange",
        "keydown" => "onkeydown", "keyup" => "onkeyup", "keypress" => "onkeypress",
        "focus" => "onfocus", "blur" => "onblur", "focusin" => "onfocusin", "focusout" => "onfocusout",
        "submit" => "onsubmit", "reset" => "onreset", "scroll" => "onscroll", "resize" => "onresize",
        "load" => "onload", "error" => "onerror", "message" => "onmessage", "wheel" => "onwheel",
        "contextmenu" => "oncontextmenu", "beforeunload" => "onbeforeunload",
        "touchstart" => "ontouchstart", "touchend" => "ontouchend", "touchmove" => "ontouchmove",
        "hashchange" => "onhashchange", "popstate" => "onpopstate", "select" => "onselect",
        "toggle" => "ontoggle", "close" => "onclose", "cancel" => "oncancel",
        "transitionend" => "ontransitionend", "animationend" => "onanimationend",
        "animationstart" => "onanimationstart", "animationiteration" => "onanimationiteration",
        "webkitAnimationEnd" => "onwebkitanimationend", "webkitTransitionEnd" => "onwebkittransitionend",
        "webkitAnimationStart" => "onwebkitanimationstart", "webkitAnimationIteration" => "onwebkitanimationiteration",
        _ => return crate::webidl::dom::event_hooks::eh_inline_handler_key(ty_s).map(Cow::Owned),
    };
    Some(Cow::Borrowed(k))
}

pub(super) fn legacy_event_type_alias(ty: &str) -> Option<&'static str> {
    Some(match ty {
        "animationstart" => "webkitAnimationStart",
        "animationiteration" => "webkitAnimationIteration",
        "animationend" => "webkitAnimationEnd",
        "transitionend" => "webkitTransitionEnd",
        _ => return None,
    })
}

pub(super) fn apply_on_prop_return<'a>(
    tc: &mut v8::PinScope<'a, '_>,
    ev: &EventView<'a>,
    is_beforeunload: bool,
    r: Local<'a, v8::Value>,
) {
    if is_beforeunload {
        if !r.is_null_or_undefined()
            && let Some(coerced) = r.to_string(tc)
        {
            let rvk = s(tc, "returnValue");
            let cur_rv = ev
                .obj
                .get(tc, rvk.into())
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default();
            if cur_rv.is_empty() {
                let _ = ev.obj.set(tc, rvk.into(), coerced.into());
            }
            if ev.truthy(tc, S_CANCELABLE) && !ev.truthy(tc, S_PASSIVE) {
                ev.set_bool(tc, S_PREVENTED, true);
            }
        }
    } else if r.is_boolean()
        && !r.is_true()
        && ev.truthy(tc, S_CANCELABLE)
        && !ev.truthy(tc, S_PASSIVE)
    {
        ev.set_bool(tc, S_PREVENTED, true);
    }
}

/// Resolve both a callback object's iframe window AND its non-current realm
/// `v8::Context` in a SINGLE `get_creation_context` call (non-proxy fast path).
#[inline]
pub(super) fn cb_iframe_win_and_ctx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cbo: Local<'_, v8::Object>,
) -> (
    Option<Local<'s, v8::Object>>,
    Option<Local<'s, v8::Context>>,
) {
    if cbo.is_proxy() {
        let cur = scope.get_current_context();
        let cw = ictx::object_iframe_win(scope, global, cbo);
        let ctx = ictx::object_realm_context(scope, global, cbo).filter(|c| *c != cur);
        return (cw, ctx);
    }
    let Some(ctx) = cbo.get_creation_context(scope) else {
        return (None, None);
    };
    if ctx == scope.get_current_context() {
        return (None, None);
    }
    (
        ictx::win_for_child_global(scope, ctx.global(scope)),
        Some(ctx),
    )
}

#[inline]
pub(super) fn lookup_iframe_win_fallback_fast<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    raw_iwin: Local<'a, v8::Object>,
    ty_str: &str,
    on_key: Option<&str>,
) -> Option<Local<'a, v8::Function>> {
    let key = on_key?;
    if ty_str == "error"
        && (priv_get_bool(scope, global, b"diting#g:reporting")
            || prop_bool(scope, raw_iwin, "_ditingIframeReportingError"))
    {
        return None;
    }
    let ks = if key.is_ascii() {
        istr(scope, key.as_bytes())
    } else {
        s(scope, key)
    };
    let own_fn = |sc: &mut v8::PinScope<'a, '_>, o: Local<'a, v8::Object>| {
        (o.has_own_property(sc, ks.into()) == Some(true))
            .then(|| o.get(sc, ks.into()).and_then(as_fn))
            .flatten()
    };
    let fo_pk = crate::realm_state::cached_extra_priv(scope, 7, b"diting#frameOn");
    if let Some(m) = raw_iwin.get_private(scope, fo_pk).and_then(as_obj)
        && let Some(f) = own_fn(scope, m)
    {
        return Some(f);
    }
    // Note: all standard `__windowOnHandlers` setters sync into Oilpan `ListenerStore`
    // (`F_ON_PROP`) via `sync_on_handler_listener`, so only the 4 legacy `webkit*` names
    // or non-standard custom `on*` own properties on `raw_iwin` need fallback lookup.
    if matches!(
        ty_str,
        "webkitAnimationEnd"
            | "webkitAnimationIteration"
            | "webkitAnimationStart"
            | "webkitTransitionEnd"
    ) {
        let wh_k = crate::realm_state::cached_ev_misc_key(scope, 8);
        if raw_iwin.has_own_property(scope, wh_k.into()) == Some(true)
            && let Some(st) = raw_iwin.get(scope, wh_k.into()).and_then(as_obj)
            && let Some(f) = own_fn(scope, st)
        {
            return Some(f);
        }
    }
    (!crate::webidl::dom::events_handlers::is_window_event_name(ty_str))
        .then(|| own_fn(scope, raw_iwin))
        .flatten()
}

#[inline]
pub(super) fn call_hook_noarg<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    h: Option<Local<'a, v8::Object>>,
    name: &str,
) {
    if let Some(h) = h
        && let Some(f) = hook_fn(scope, h, name)
    {
        let u = v8::undefined(scope);
        f.call(scope, u.into(), &[]);
    }
}

#[inline]
pub(super) fn has_click_in_progress(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
) -> bool {
    let k = crate::realm_state::cached_ev_misc_key(scope, 0);
    target.has_own_property(scope, k.into()) == Some(true)
        && target
            .get(scope, k.into())
            .is_some_and(|v| v.boolean_value(scope))
}

#[inline]
pub(super) fn has_stamped_incumbent_now(scope: &v8::PinScope<'_, '_>) -> bool {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let rp = fp.realm_state.get();
        if !rp.is_null() {
            // SAFETY: `fp.alive` guarantees `WebidlRealmState` is live on this isolate.
            return unsafe { &*rp }.has_stamped_incumbent.get();
        }
    }
    crate::realm_state::with_active_realm_ref(scope, |st| st.has_stamped_incumbent.get())
        .unwrap_or(true)
}

#[inline]
pub(super) fn dom_mutation_epoch_fast(scope: &v8::PinScope<'_, '_>) -> u64 {
    crate::dom_wrapper::with_fast_dom_tree(scope, |d| d.0.mutation_epoch())
        .or_else(|| crate::dom_direct::with_dom_tree_ref(scope, |d| d.0.mutation_epoch()))
        .unwrap_or(0)
}

/// Fast zero-allocation same-origin `WindowProxy` resolution for direct child
/// iframes in the main document, skipping `owner_doc_get` (`priv_get_with_pk`),
/// `_domainSet`, `document_url`, `is_same_origin_with_host`, and `diting#iframeWinProxy`
/// property lookups on every iframe event dispatch.
#[inline]
pub(super) fn fast_iframe_event_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    _od: Local<'_, v8::Object>,
    w: Local<'s, v8::Object>,
    win_verified_from_doc: bool,
) -> Local<'s, v8::Object> {
    // fast-path: non-packed/proxy/detached/foreign iframes fall back to `event_target_for_iframe_win`.
    if !el.is_proxy()
        && crate::dom_wrapper::iframe_fast_is_win_xo_or_sb(scope, w) == Some(false)
        && !ictx::any_iframe_domain_set(scope)
        && let Some((el_nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        && el_nid >= 0
        && crate::dom_wrapper::node_creation_realm(scope, el_nid) == 0
        && crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            h.is_connected(el_nid) && !h.has_attribute_ns(el_nid, "", "sandbox")
        }) == Some(true)
    {
        let pk_blk = crate::realm_state::cached_extra_priv(scope, 0, b"diting#iframeBlocked");
        let blocked = el
            .get_private(scope, pk_blk)
            .is_some_and(|v| !v.is_undefined() && v.boolean_value(scope));
        if !blocked {
            let win_ok = win_verified_from_doc || {
                let pk_win = crate::realm_state::cached_extra_priv(scope, 1, b"diting#iframeWin");
                el.get_private(scope, pk_win)
                    .and_then(as_obj)
                    .is_some_and(|ew| ew.strict_equals(w.into()))
            };
            if win_ok {
                if let Some(p) =
                    crate::webidl::iframe::iframe_proxy::cached_window_proxy_for_el(scope, el)
                {
                    return p;
                }
                let pk_prox =
                    crate::realm_state::cached_extra_priv(scope, 2, b"diting#iframeWinProxy");
                if let Some(p) = el.get_private(scope, pk_prox).and_then(as_obj) {
                    crate::webidl::iframe::iframe_proxy::cache_window_proxy_in_child_ctx(
                        scope, global, el, w, p,
                    );
                    return p;
                }
            }
        }
    }
    crate::webidl::iframe::iframe_proxy::event_target_for_iframe_win(scope, global, w)
}

#[inline]
pub(super) fn build_fast_iframe_doc_event_path<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    doc: Local<'s, v8::Object>,
    el: Local<'s, v8::Object>,
    ty_str: &str,
) -> Option<FastEventPath<'s>> {
    let active = crate::dom_wrapper::iframe_fast_doc_is_fully_active(scope, doc)
        .unwrap_or_else(|| iframe_doc_is_fully_active(scope, global, doc));
    let w_from_fast = crate::dom_wrapper::iframe_fast_doc_win(scope, doc);
    let win_verified = w_from_fast.is_some();
    let w_opt = w_from_fast
        .or_else(|| crate::webidl::core::v8_util::priv_get_obj(scope, el, b"diting#iframeWin"));
    let mut iframe_win = None;
    let mut lazy_objs: Vec<Option<Local<'s, v8::Object>>> = Vec::with_capacity(2);
    let mut kinds: Vec<event_hooks::PathTargetKind<'s>> = Vec::with_capacity(2);
    let mut tail_objs: Vec<Local<'s, v8::Object>> = Vec::new();
    let doc_root_nid = crate::dom_wrapper::iframe_fast_doc_root_nid(scope, doc).filter(|&rn| {
        rn >= 0
            && crate::dom_wrapper::iframe_fast_doc_for_root_nid(scope, rn)
                .is_some_and(|d| d.strict_equals(doc.into()))
    });
    // fast-path: non-packed / proxy iframe elements fall back to `tail_objs` globals below.
    let el_nid = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .filter(|&n| n >= 0)
        .unwrap_or(-1);
    let mut lazy_tail = doc_root_nid.map(|rn| LazyPathTail::Iframe {
        root_nid: rn,
        el_nid,
        append_win: false,
    });
    lazy_objs.push(Some(doc));
    kinds.push(event_hooks::PathTargetKind::IframeDoc);
    if lazy_tail.is_none() {
        tail_objs.push(doc);
    }
    if let Some(w) = w_opt {
        if active
            || prop_bool(scope, el, "isConnected")
            || prop_bool(scope, el, "_isAuxPopup")
            || prop_bool(scope, el, "_iframeUnloading")
        {
            iframe_win = Some(w);
        }
        if ty_str != "load" && active {
            let et = fast_iframe_event_target(scope, global, el, doc, w, win_verified);
            if !et.strict_equals(global.into()) {
                lazy_objs.push(Some(et));
                kinds.push(event_hooks::PathTargetKind::IframeWin(w));
                if let Some(LazyPathTail::Iframe { append_win, .. }) = &mut lazy_tail {
                    *append_win = true;
                } else {
                    tail_objs.push(et);
                }
            } else if let Some(dv) = prop_obj(scope, doc, "defaultView")
                && !dv.strict_equals(global.into())
            {
                lazy_objs.push(Some(dv));
                kinds.push(event_hooks::PathTargetKind::IframeWin(w));
                if lazy_tail.take().is_some() {
                    tail_objs.push(doc);
                }
                tail_objs.push(dv);
            }
        }
    } else if ty_str != "load"
        && active
        && let Some(dv) = prop_obj(scope, doc, "defaultView")
        && !dv.strict_equals(global.into())
    {
        lazy_objs.push(Some(dv));
        kinds.push(event_hooks::PathTargetKind::Generic);
        if lazy_tail.take().is_some() {
            tail_objs.push(doc);
        }
        tail_objs.push(dv);
    }
    let has_shadow = !active;
    let path = if has_shadow {
        lazy_objs.iter().filter_map(|o| *o).collect()
    } else {
        Vec::new()
    };
    let meta = if has_shadow {
        vec![
            PathNodeMeta {
                nid: -1,
                scope_root_nid: -1,
                in_shadow: false,
                is_closed_sr: false,
            };
            path.len()
        ]
    } else {
        Vec::new()
    };
    Some(FastEventPath {
        path,
        lazy_objs: if has_shadow { Vec::new() } else { lazy_objs },
        kinds,
        raw_nids: Vec::new(),
        append_global: false,
        tail_objs,
        lazy_tail,
        meta,
        shadow_links: Vec::new(),
        has_shadow,
        has_closed_shadow: false,
        orig_target_in_shadow: false,
        all_targets_fully_active: active,
        iframe_win,
        start_nid: None,
        has_listener_mask: u64::MAX,
        has_listener_overflow: Vec::new(),
        path_listener_epoch: 0,
        path_dom_mut_epoch: 0,
    })
}

#[inline]
pub(super) fn build_fast_single_target_path<'s>(
    target: Local<'s, v8::Object>,
    kind: event_hooks::PathTargetKind<'s>,
    append_global: bool,
    active: bool,
    iframe_win: Option<Local<'s, v8::Object>>,
) -> FastEventPath<'s> {
    let meta = if !active {
        vec![PathNodeMeta {
            nid: -1,
            scope_root_nid: -1,
            in_shadow: false,
            is_closed_sr: false,
        }]
    } else {
        Vec::new()
    };
    FastEventPath {
        path: if !active { vec![target] } else { Vec::new() },
        lazy_objs: if active {
            vec![Some(target)]
        } else {
            Vec::new()
        },
        kinds: vec![kind],
        raw_nids: Vec::new(),
        append_global,
        tail_objs: Vec::new(),
        lazy_tail: Some(if append_global {
            LazyPathTail::MainGlobal
        } else {
            LazyPathTail::None
        }),
        meta,
        shadow_links: Vec::new(),
        has_shadow: !active,
        has_closed_shadow: false,
        orig_target_in_shadow: false,
        all_targets_fully_active: active,
        iframe_win,
        start_nid: None,
        has_listener_mask: u64::MAX,
        has_listener_overflow: Vec::new(),
        path_listener_epoch: 0,
        path_dom_mut_epoch: 0,
    }
}

pub(super) fn build_fast_non_nid_fallback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    target: Local<'s, v8::Object>,
    has_iframes: bool,
) -> Option<FastEventPath<'s>> {
    if has_iframes {
        if prop_i32(scope, target, "nodeType") == Some(9)
            && get_prop(scope, target, "_iframeEl").is_some_and(|v| !v.is_undefined())
        {
            return None;
        }
        let active = target_is_fully_active(scope, global, target);
        let iwin = event_hooks::iframe_win_for_target(scope, global, target);
        let kind = match iwin {
            Some(w) if target.is_proxy() || target.strict_equals(w.into()) => {
                event_hooks::PathTargetKind::IframeWin(w)
            }
            _ => event_hooks::PathTargetKind::Generic,
        };
        return Some(build_fast_single_target_path(
            target, kind, false, active, iwin,
        ));
    }
    Some(build_fast_single_target_path(
        target,
        event_hooks::PathTargetKind::Generic,
        false,
        true,
        None,
    ))
}

#[inline]
pub(super) fn is_reporting_error_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    if !global.is_proxy() {
        let pk = crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting#g:reporting");
        return global
            .get_private(scope, pk)
            .is_some_and(|v| !v.is_undefined() && v.boolean_value(scope));
    }
    priv_get_bool(scope, global, b"diting#g:reporting")
}

#[inline]
pub(super) fn is_legacy_anim_or_trans_event(ty_s: &str) -> bool {
    matches!(
        ty_s,
        "animationstart"
            | "animationiteration"
            | "animationend"
            | "transitionend"
            | "webkitAnimationStart"
            | "webkitAnimationIteration"
            | "webkitAnimationEnd"
            | "webkitTransitionEnd"
    )
}

// ---------------------------------------------------------------------------
// Pure-Rust O(depth) retargeting & closed-shadow composedPath filtering
// ---------------------------------------------------------------------------

#[inline]
pub(super) fn find_shadow_link(links: &[ShadowScopeLink], sr_nid: i32) -> Option<ShadowScopeLink> {
    links.iter().copied().find(|l| l.sr_nid == sr_nid)
}

#[inline]
pub(super) fn can_access_sr(
    links: &[ShadowScopeLink],
    cur_scope_root: i32,
    target_sr: i32,
) -> bool {
    let mut r = cur_scope_root;
    for _ in 0..64 {
        if r < 0 {
            return false;
        }
        if r == target_sr {
            return true;
        }
        match find_shadow_link(links, r) {
            Some(link) => r = link.host_scope_root_nid,
            None => return false,
        }
    }
    false
}

/// Retarget `(orig_nid, orig_scope_root)` against `cur_scope_root` in O(shadow_depth)
/// pure Rust integer arithmetic. Returns `(retargeted_nid, retargeted_is_in_shadow)`.
#[inline]
pub(super) fn retarget_nid(
    links: &[ShadowScopeLink],
    orig_nid: i32,
    orig_scope_root: i32,
    cur_scope_root: i32,
) -> (i32, bool) {
    let mut cand = orig_nid;
    let mut root = orig_scope_root;
    for _ in 0..64 {
        let Some(link) = find_shadow_link(links, root) else {
            return (cand, false);
        };
        if can_access_sr(links, cur_scope_root, root) {
            return (cand, true);
        }
        cand = link.host_nid;
        root = link.host_scope_root_nid;
    }
    (cand, false)
}

/// Build the closed-shadow-filtered `composedPath()` V8 array for `cur_scope_root`
/// purely from precomputed `meta` + `shadow_links` (zero V8 property lookups!).
pub(super) fn build_closed_visible_path_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    path: &[Local<'s, v8::Object>],
    meta: &[PathNodeMeta],
    links: &[ShadowScopeLink],
    cur_scope_root: i32,
) -> Local<'s, v8::Value> {
    let mut hidden_srs: [i32; 16] = [-1; 16];
    let mut hidden_len = 0usize;
    let mut hidden_overflow: Vec<i32> = Vec::new();
    for m in meta {
        if m.is_closed_sr && !can_access_sr(links, cur_scope_root, m.nid) {
            if hidden_len < hidden_srs.len() {
                if !hidden_srs[..hidden_len].contains(&m.nid) {
                    hidden_srs[hidden_len] = m.nid;
                    hidden_len += 1;
                }
            } else if !hidden_overflow.contains(&m.nid) {
                hidden_overflow.push(m.nid);
            }
        }
    }
    if hidden_len == 0 {
        let elems: Vec<Local<v8::Value>> = path.iter().map(|o| (*o).into()).collect();
        return v8::Array::new_with_elements(scope, &elems).into();
    }
    let is_hidden = |sr: i32| -> bool {
        hidden_srs[..hidden_len].contains(&sr)
            || (!hidden_overflow.is_empty() && hidden_overflow.contains(&sr))
    };
    let mut elems: Vec<Local<v8::Value>> = Vec::with_capacity(path.len());
    'outer: for (idx, &obj) in path.iter().enumerate() {
        let mut r = meta[idx].scope_root_nid;
        for _ in 0..64 {
            if r < 0 {
                break;
            }
            if is_hidden(r) {
                continue 'outer;
            }
            match find_shadow_link(links, r) {
                Some(link) => r = link.host_scope_root_nid,
                None => break,
            }
        }
        elems.push(obj.into());
    }
    v8::Array::new_with_elements(scope, &elems).into()
}

/// Resolve a retargeted `NodeId` to its `Local<v8::Object>`, preferring an O(path)
/// hit in `path` (all shadow hosts are already in `path` for composed events) or
/// `wrapper_get_fast` / `wrap_nid_fast`.
#[inline]
pub(super) fn resolve_retargeted_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    path: &[Local<'s, v8::Object>],
    meta: &[PathNodeMeta],
    target: Local<'s, v8::Object>,
    rt_nid: i32,
) -> Local<'s, v8::Object> {
    if meta.first().is_some_and(|m| m.nid == rt_nid) {
        return target;
    }
    for (idx, m) in meta.iter().enumerate() {
        if m.nid == rt_nid {
            return path[idx];
        }
    }
    if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, rt_nid) {
        return hit;
    }
    as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
        scope, global, rt_nid,
    ))
    .unwrap_or(target)
}
