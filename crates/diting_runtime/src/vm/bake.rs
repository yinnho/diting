//! Prelude and snapshot-bake machinery for [`super::Vm`].
//!
//! Keeps the ring-shaped JS settlement prelude, `install_faces`, and
//! `create_snapshot*` together while leaving `vm.rs` focused on live isolate
//! lifecycle and event-loop dispatch.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::snapshot;

use super::{
    ensure_v8, promise_reject_callback, spawn_callback, ActiveRealmSlot, InFunctionCtorSlot,
    InternalCodegenBypassSlot, RealmSlots, TrustedFunctionArgsSlot,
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
const PRELUDE: &str = r#"
"use strict";
const RING_SIZE = 4 * 1024;
let nextPromiseId = 0;
// slot = [resolve, reject, id] or null; the id rides along so a reused
// slot is never mistaken for the evicted promise now living in the map.
const promiseRing = new Array(RING_SIZE).fill(null);
const promiseMap = new Map();

// const, not a function declaration: a top-level declaration would mint a NON-configurable, enumerable window property
// (visible to for-in / JSON / spread); a script-scope lexical stays reachable to every later script without being one.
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
    if (entry === undefined) return; // stale or unknown: absorb, keep delivering
    promiseMap.delete(id);
  }
  if (ok) entry[0](payload);
  else entry[1](new Error(payload));
};
// Driver probe: register a promise in the table, return its id. The .then
// taps make settlement observable from Rust without extra plumbing — the
// microtask drain flips the global, eval reads it.
globalThis.__diting_defer = function () {
  const r = __diting_register();
  r.promise.then(
    function (v) { globalThis.__diting_lastResolved = String(v); },
    function (e) { globalThis.__diting_lastRejected = String(e && e.message || e); }
  );
  return r.id;
};
// The async op face: register a promise, hand the op to Rust
// (__diting_spawn is a raw native callback installed from the Rust side),
// return the promise. This is the op_sleep shape bootstrap.js runs page
// timers on; here it drives AfterTicks futures inside the driver.
globalThis.__diting_op_sleep = function (ticks, payload) {
  const r = __diting_register();
  globalThis.__diting_spawn(r.id, ticks, String(payload));
  return r.promise;
};
// The async-op stub (batch 10c): install wraps every async op's raw fn
// in this trampoline — allocate the ring-table promise, prepend its id,
// hand off to Rust, return the promise. deno_core's setUpAsyncStub law:
// async wrappers never build promises on the Rust side, so no op callback
// ever needs to call JS.
globalThis.__diting_wrap_async = function (raw) {
  return function () {
    const r = __diting_register();
    const withId = [r.id];
    for (let i = 0; i < arguments.length; i++) withId.push(arguments[i]);
    raw.apply(null, withId);
    return r.promise;
  };
};
// Rejection-handler registration (10d): the raw tracking lives in Rust
// (promise_reject_callback + the RejectionSlot); the HANDLERS live in JS land
// so a snapshot restore needs no handle rehydration — deno_core 0.411
// serialized the registered Global into its snapshot sidecar instead
// (runtime/snapshot.rs), the one face our container law rejects: bake the
// binding, not the handle. The host's shell exposes these as
// Deno.core.set{Unhandled,Handled}PromiseRejectionHandler while the shell
// lives; the host's bootstrap registers its window-event handlers at bake
// time and the closures ride the blob. Rust reads the handler globals live
// each dispatch round (Vm::dispatch_rejections).
globalThis.__diting_set_unhandled_rejection_handler = function (h) {
  globalThis.__ditingUnhandledRejectionHandler = h;
};
globalThis.__diting_set_handled_rejection_handler = function (h) {
  globalThis.__ditingHandledRejectionHandler = h;
};
// Test taps — deno exposes the same pair for wraparound testing.
globalThis.__diting_setNextId = function (n) { nextPromiseId = n; };
globalThis.__diting_tableCounts = function () {
  let ring = 0;
  for (let i = 0; i < RING_SIZE; i++) if (promiseRing[i] !== null) ring++;
  return ring + "," + promiseMap.size;
};
"#;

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

    let startup_data = isolate
        .create_blob(v8::FunctionCodeHandling::Keep)
        .expect("snapshot blob builds");
    snapshot::serialize(&startup_data, &snapshot::sidecar_v1())
}
