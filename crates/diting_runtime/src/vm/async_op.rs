//! Async op settlement payload (`Triplet`, `AsyncV8Value`) and parking helpers
//! (`spawn_async_op`, `spawn_async_op_v8`) for the V8 `OpDriver`.

use std::future::Future;
use std::rc::Rc;

use super::{active_realm_slots, realm_slots_from_scope};

/// Typed V8 value settled directly into a JS Promise by [`spawn_async_op_v8`]
/// without JSON stringification/parsing.
pub trait AsyncV8Value {
    fn to_v8<'a, 'i>(&self, scope: &mut v8::PinScope<'a, 'i>) -> v8::Local<'a, v8::Value>;
}

/// One completed async-op result on its way to a JS promise.
#[derive(Clone, Default)]
pub struct Triplet {
    pub promise_id: i32,
    pub ok: bool,
    /// Serialized string payload when `v8_payload` is `None`.
    pub payload: String,
    /// Direct typed V8 payload (takes precedence over `payload` when `Some`).
    pub v8_payload: Option<Rc<dyn AsyncV8Value>>,
}

impl std::fmt::Debug for Triplet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Triplet")
            .field("promise_id", &self.promise_id)
            .field("ok", &self.ok)
            .field("payload", &self.payload)
            .field("has_v8_payload", &self.v8_payload.is_some())
            .finish()
    }
}

impl PartialEq for Triplet {
    fn eq(&self, other: &Self) -> bool {
        self.promise_id == other.promise_id
            && self.ok == other.ok
            && self.payload == other.payload
            && self.v8_payload.is_none()
            && other.v8_payload.is_none()
    }
}

impl Eq for Triplet {}

impl Triplet {
    pub fn new(promise_id: i32, ok: bool, payload: String) -> Self {
        Self {
            promise_id,
            ok,
            payload,
            v8_payload: None,
        }
    }

    pub fn ok_v8(promise_id: i32, value: impl AsyncV8Value + 'static) -> Self {
        Self {
            promise_id,
            ok: true,
            payload: String::new(),
            v8_payload: Some(Rc::new(value)),
        }
    }
}

/// The normalized completion of an async op body: `Ok` resolves the
/// promise with the payload string, `Err` rejects it with the message.
pub type AsyncOpOutcome = Result<String, String>;

/// Park an async op future on the currently active realm's `OpDriver`
/// against a promise id already allocated in the JS ring table.
///
/// Returns false when the isolate has no active realm (not our shell).
pub fn spawn_async_op(
    isolate: &v8::Isolate,
    promise_id: i32,
    fut: impl Future<Output = AsyncOpOutcome> + 'static,
) -> bool {
    let Some(realm) = active_realm_slots(isolate) else {
        return false;
    };
    realm.driver.borrow_mut().spawn(async move {
        match fut.await {
            Ok(payload) => Triplet::new(promise_id, true, payload),
            Err(message) => Triplet::new(promise_id, false, message),
        }
    });
    true
}

/// Park an async op future on the current context's `OpDriver` (resolving via
/// `Context::get_slot::<RealmSlots>()` first, then `ActiveRealmSlot`) so async
/// ops triggered from V8 foreground tasks outside `ActiveRealmGuard` still
/// target the owning context.
pub fn spawn_async_op_in_scope(
    scope: &v8::PinScope<'_, '_>,
    promise_id: i32,
    fut: impl Future<Output = AsyncOpOutcome> + 'static,
) -> bool {
    let Some(realm) = realm_slots_from_scope(scope) else {
        return false;
    };
    realm.driver.borrow_mut().spawn(async move {
        match fut.await {
            Ok(payload) => Triplet::new(promise_id, true, payload),
            Err(message) => Triplet::new(promise_id, false, message),
        }
    });
    true
}

/// Park an async op future that settles directly with a typed [`AsyncV8Value`]
/// (zero JSON round-trip) on the active realm's `OpDriver`.
pub fn spawn_async_op_v8<T: AsyncV8Value + 'static>(
    isolate: &v8::Isolate,
    promise_id: i32,
    fut: impl Future<Output = Result<T, String>> + 'static,
) -> bool {
    let Some(realm) = active_realm_slots(isolate) else {
        return false;
    };
    realm.driver.borrow_mut().spawn(async move {
        match fut.await {
            Ok(val) => Triplet::ok_v8(promise_id, val),
            Err(message) => Triplet::new(promise_id, false, message),
        }
    });
    true
}

/// Context-aware twin of [`spawn_async_op_v8`] resolving the owning realm via
/// `Context::get_slot::<RealmSlots>()` first.
pub fn spawn_async_op_v8_in_scope<T: AsyncV8Value + 'static>(
    scope: &v8::PinScope<'_, '_>,
    promise_id: i32,
    fut: impl Future<Output = Result<T, String>> + 'static,
) -> bool {
    let Some(realm) = realm_slots_from_scope(scope) else {
        return false;
    };
    realm.driver.borrow_mut().spawn(async move {
        match fut.await {
            Ok(val) => Triplet::ok_v8(promise_id, val),
            Err(message) => Triplet::new(promise_id, false, message),
        }
    });
    true
}

/// Wake the currently active realm's event-loop waker directly without
/// spawning an `op_sleep(0)` future or allocating a JS `Promise`.
pub fn wake_active_loop(isolate: &v8::Isolate) {
    if let Some(realm) = active_realm_slots(isolate) {
        realm.driver.borrow().wake_loop();
    }
}

/// Context-aware twin of [`wake_active_loop`] resolving the owning realm via
/// `Context::get_slot::<RealmSlots>()` first (so macrotasks/timers armed during
/// a V8 foreground task wake their own owning context).
pub fn wake_current_loop(scope: &v8::PinScope<'_, '_>) {
    if let Some(realm) = realm_slots_from_scope(scope) {
        realm.driver.borrow().wake_loop();
    }
}
