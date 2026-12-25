//! Prelude and snapshot-bake machinery for [`super::Vm`].
//!
//! Keeps the ring-shaped JS settlement prelude, `install_faces`, and
//! `create_snapshot*` together while leaving `vm.rs` focused on live isolate
//! lifecycle and event-loop dispatch.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::snapshot;

use super::{
    ActiveRealmSlot, InFunctionCtorSlot, InternalCodegenBypassSlot, RealmSlots,
    TrustedFunctionArgsSlot, WsIframeCspVerifiedSlot, ensure_v8, promise_reject_callback,
    spawn_callback,
};

/// The JS face of settlement — our own promise table, ring-shaped.
///
/// The law is deno_core's (00_infra.js, learned not copied): a fixed ring
/// holds the live promises, `slot = id % RING_SIZE`; a slot reclaimed
/// while its entry is still pending evicts that entry to an overflow Map
/// keyed on the entry's OWN id (so the id counter wrapping back to zero
/// can never mistake a reused slot for the older promise). Ids stay
/// non-negative i32 — the counter wraps at 2^31-1, same arithmetic deno's
/// async op stubs use. Known inherited limit (documented upstream too): a
/// promise pending while 2^31 more ids dispatch gets its id reused and
/// the older map entry silently lost — no real workload spans that.
///
/// ONE deliberate divergence: deno's resolve THROWS on a missing id
/// ("Missing promise @ N"). Ours absorbs — a settle racing a page
/// teardown or a parked-batch replay must not kill the batch (a throw
/// parks + poison-drops it), and the Missing-absorb law is already
/// pinned by the vm tests. Kept in sync with the Rust call in
/// [`super::entry::deliver_batch`]: (id, ok, payload).
/// Kept deliberately minimal (A5-audited kernel ring-table prelude):
/// - Fixed 4096-slot JS ring + overflow Map avoids per-op C++ `Global<PromiseResolver>`
///   allocation/teardown churn and serializes cleanly into V8 heap snapshots with
///   zero sidecar handle rehydration.
/// - `const __diting_register` stays a lexical script-scope binding so it never
///   creates a non-configurable enumerable property on `globalThis`.
/// - `__diting_defer`, `__diting_op_sleep`, `__diting_setNextId`, and
///   `__diting_tableCounts` are exercised directly by the `diting_runtime`
///   integration test suite (`snapshot_restore`, `host_faces`, `async_glue`).
const PRELUDE: &str = r#""use strict";
const RING_SIZE = 4 * 1024;
let nextPromiseId = 0;
const promiseRing = new Array(RING_SIZE).fill(null);
const promiseMap = new Map();
const __diting_register = function () {
  const id = nextPromiseId;
  nextPromiseId = (id + 1) & 0x7fffffff;
  const idx = id % RING_SIZE;
  const old = promiseRing[idx];
  if (old !== null) promiseMap.set(old[2], old);
  const promise = new Promise(function (resolve, reject) {
    promiseRing[idx] = [resolve, reject, id];
  });
  return { id: id, promise: promise };
};
globalThis.__diting_lastResolved = null;
globalThis.__diting_lastRejected = null;
globalThis.__diting_settle = function (id, ok, payload) {
  const idx = id % RING_SIZE;
  let entry = promiseRing[idx];
  if (entry !== null && entry[2] === id) {
    promiseRing[idx] = null;
  } else {
    entry = promiseMap.get(id);
    if (entry === undefined) return;
    promiseMap.delete(id);
  }
  if (ok) entry[0](payload);
  else entry[1](new Error(payload));
};
globalThis.__diting_defer = function () {
  const r = __diting_register();
  r.promise.then(
    function (v) { globalThis.__diting_lastResolved = String(v); },
    function (e) { globalThis.__diting_lastRejected = String(e && e.message || e); }
  );
  return r.id;
};
globalThis.__diting_op_sleep = function (ticks, payload) {
  const r = __diting_register();
  globalThis.__diting_spawn(r.id, ticks, String(payload));
  return r.promise;
};
globalThis.__diting_wrap_async = function (raw) {
  return function () {
    const r = __diting_register();
    const withId = [r.id];
    for (let i = 0; i < arguments.length; i++) withId.push(arguments[i]);
    raw.apply(null, withId);
    return r.promise;
  };
};
globalThis.__diting_set_unhandled_rejection_handler = function (h) {
  globalThis.__ditingUnhandledRejectionHandler = h;
};
globalThis.__diting_set_handled_rejection_handler = function (h) {
  globalThis.__ditingHandledRejectionHandler = h;
};
globalThis.__diting_setNextId = function (n) { nextPromiseId = n; };
globalThis.__diting_tableCounts = function () {
  let ring = 0;
  for (let i = 0; i < RING_SIZE; i++) if (promiseRing[i] !== null) ring++;
  return ring + "," + promiseMap.size;
};"#;

/// Bake the JS face into a context: run the PRELUDE, install the raw
/// `__diting_spawn` callback. Both the fresh-vm path ([`super::Vm::build`]) and
/// the snapshot creator ([`create_snapshot`]) go through this one
/// function — the baked shell and the live one can never drift apart.
pub(super) fn install_faces(isolate: &mut v8::OwnedIsolate, context: &v8::Global<v8::Context>) {
    v8::scope_with_context!(cs, isolate, context);
    let src = v8::String::new(cs, PRELUDE).expect("prelude source fits");
    let script = v8::Script::compile(cs, src, None).expect("prelude compiles");
    script.run(cs).expect("prelude runs");

    // The native op entry: a raw callback function, no template
    // machinery needed.
    let global = cs.get_current_context().global(cs);
    let spawn_name = v8::String::new(cs, "__diting_spawn").unwrap();
    let spawn_fn =
        v8::Function::new_raw(cs, spawn_callback).expect("__diting_spawn template builds");
    spawn_fn.set_name(spawn_name);
    global.set(cs, spawn_name.into(), spawn_fn.into());
    // Native (Rust-backed) interfaces supplied by upper layers (e.g. diting_webidl).
    if let Some(install_native) = crate::hooks::runtime_hooks().and_then(|h| h.install_native_faces)
    {
        install_native(cs, global);
    }
}

/// Snapshot bake hook invoked right after a named script completes.
pub type SnapshotHook = fn(&mut v8::PinScope<'_, '_>, v8::Local<v8::Object>);

/// Bake the dormant shell into our container format (batch 5). The
/// creator runs the same [`install_faces`] a fresh [`super::Vm`] runs, so the
/// blob IS a fresh vm's heap: promise table empty, faces installed, the
/// spawn callback pinned through [`crate::snapshot::external_references`]
/// — V8 stores snapshotted raw callbacks by INDEX into that table, so
/// every restore must pass the SAME table (append-only, order
/// load-bearing).
pub fn create_snapshot(scripts: &[(&str, &str)], consts: &[&'static v8::OneByteConst]) -> Vec<u8> {
    create_snapshot_with_hooks(scripts, consts, &[])
}

/// Snapshot index (for `v8::Context::from_snapshot`) of the bare ECMAScript-only
/// context baked alongside the default main-window context (`Context[0]`).
/// Child iframe realms deserialize this clean context so no main-window WebIDL
/// own properties (`document`, `history`, `WebSocket`, `trustedTypes`, ...)
/// shadow `_IframeWindow` on the child global's prototype chain.
pub const BARE_CONTEXT_SNAPSHOT_INDEX: usize = 0;

/// Same as [`create_snapshot`], additionally invoking each `(after_script, hook)`
/// in pure Rust right after `after_script` finishes executing.
pub fn create_snapshot_with_hooks(
    scripts: &[(&str, &str)],
    consts: &[&'static v8::OneByteConst],
    hooks: &[(&str, SnapshotHook)],
) -> Vec<u8> {
    ensure_v8();
    snapshot::register_script_consts(consts);
    let mut isolate = v8::Isolate::snapshot_creator(Some(snapshot::external_references()), None);
    let realm_slots = Rc::new(RealmSlots::new(0));
    isolate.set_slot::<ActiveRealmSlot>(ActiveRealmSlot(Rc::new(RefCell::new(Some(
        realm_slots.clone(),
    )))));
    isolate.set_slot::<InternalCodegenBypassSlot>(InternalCodegenBypassSlot(Rc::new(Cell::new(0))));
    isolate.set_slot::<TrustedFunctionArgsSlot>(TrustedFunctionArgsSlot(Rc::new(Cell::new(0))));
    isolate.set_slot::<InFunctionCtorSlot>(InFunctionCtorSlot(Rc::new(Cell::new(0))));
    isolate.set_slot::<WsIframeCspVerifiedSlot>(WsIframeCspVerifiedSlot(Rc::new(Cell::new(0))));
    isolate.set_promise_reject_callback(promise_reject_callback);

    let context = {
        v8::scope!(let scope, &mut isolate);
        let context = v8::Context::new(scope, Default::default());
        v8::Global::new(scope, context)
    };
    install_faces(&mut isolate, &context);
    {
        v8::scope_with_context!(cs, &mut isolate, &context);
        for &(target, hook_fn) in hooks {
            if target.is_empty() {
                let global = cs.get_current_context().global(cs);
                hook_fn(cs, global);
            }
        }
        for (i, (name, src)) in scripts.iter().enumerate() {
            {
                v8::tc_scope!(let tc, cs);
                let external = consts
                    .get(i)
                    .filter(|c| !c.as_str().is_empty())
                    .and_then(|c| v8::String::new_from_onebyte_const(tc, c));
                let s = external
                    .unwrap_or_else(|| v8::String::new(tc, src).expect("script source fits"));
                match v8::Script::compile(tc, s, None).and_then(|script| script.run(tc)) {
                    Some(_) => {}
                    None if tc.has_terminated() => {
                        panic!("{name} terminated during snapshot creation")
                    }
                    None => {
                        let msg = tc
                            .message()
                            .map(|m| m.get(tc).to_rust_string_lossy(tc))
                            .unwrap_or_else(|| "<no message>".into());
                        panic!("{name} failed during snapshot creation: {msg}");
                    }
                }
            }
            for &(target, hook_fn) in hooks {
                if *name == target {
                    let global = cs.get_current_context().global(cs);
                    hook_fn(cs, global);
                }
            }
        }
    }
    // Release any Global handles queued during snapshot script execution before
    // `create_blob` asserts zero live persistent handles.
    realm_slots.clear_globals();
    {
        v8::scope_with_context!(cs, &mut isolate, &context);
        let local = cs.get_current_context();
        cs.set_default_context(local);
    }
    drop(context);
    {
        // Bake a bare ECMAScript-only context at `BARE_CONTEXT_SNAPSHOT_INDEX`
        // for fast, clean per-iframe child realms (genuine per-realm V8
        // intrinsics without main-window WebIDL own properties).
        v8::scope!(let scope, &mut isolate);
        let bare_ctx = v8::Context::new(scope, Default::default());
        let bare_idx = scope.add_context(bare_ctx);
        assert_eq!(bare_idx, BARE_CONTEXT_SNAPSHOT_INDEX);
    }

    // Empirical check (Wave D1): with 0 JS scripts in the snapshot, `Clear`
    // yields ~4.243 MB vs `Keep` ~4.237 MB (+6.6 KB, no savings) while forcing
    // first-call bytecode re-compilation of V8 builtins; keep `Keep`.
    let startup_data = isolate
        .create_blob(v8::FunctionCodeHandling::Keep)
        .expect("snapshot blob builds");
    snapshot::serialize(&startup_data, &snapshot::sidecar_v1())
}
