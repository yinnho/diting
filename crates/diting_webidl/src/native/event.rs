//! Event / CustomEvent as native interfaces (M3 step C). Same laws as the
//! module doc in `mod.rs`, with one storage difference: the state lives in
//! a V8 *private slot* holding a fixed-layout array, not in internal
//! fields - because `class T extends Event` allocates a plain JS object
//! for `this` (no template reserved its fields), and the base constructor
//! must be able to brand THAT too. Chrome's answer to the same subclass
//! question is the C++ wrapper; a private slot is our wrapper.
//!
//! Layout of the state array (see the `S_*` indices):
//!   type, target, currentTarget, eventPhase, bubbles, cancelable,
//!   composed, defaultPrevented, stopped, immediateStopped, inPassive,
//!   timeStamp, isTrusted, dispatched, detail, path, pathDone
//!
//! The dispatch flag (`S_DISPATCHED`) is the DOM spec's one flag: it makes
//! re-entrant dispatchEvent throw InvalidStateError (event_target.rs) and
//! initEvent inert mid-dispatch.
//!
//! isTrusted is [LegacyUnforgeable] (Chrome truth 145): an OWN accessor
//! `{e:true, c:false, getter-only}` installed per instance - the single
//! own property any event object has (`Object.getOwnPropertyNames(new
//! Event('x'))` is exactly `["isTrusted"]`).

use v8::{FunctionCallbackInfo, FunctionTemplate, Local, PropertyAttribute};

use crate::webidl::finalize::finalize_window::{
    RawCb, SyncCFunction, SyncCFunctionInfo, push_fast_cfunc_refs,
};

type Cb = unsafe extern "C" fn(*const FunctionCallbackInfo);

pub(crate) fn push_event_fast_api_refs(refs: &mut Vec<RawCb>) {
    for cf in [
        &FAST_EV_PREVENT_DEFAULT,
        &FAST_EV_STOP_PROPAGATION,
        &FAST_EV_STOP_IMMEDIATE_PROPAGATION,
        &FAST_EV_CANCEL_BUBBLE_SET,
        &FAST_EV_RETURN_VALUE_SET,
        &FAST_EV_BUBBLES_GET,
        &FAST_EV_CANCELABLE_GET,
        &FAST_EV_COMPOSED_GET,
        &FAST_EV_DEFAULT_PREVENTED_GET,
        &FAST_EV_RETURN_VALUE_GET,
        &FAST_EV_CANCEL_BUBBLE_GET,
        &FAST_EV_IS_TRUSTED_GET,
        &FAST_EV_EVENT_PHASE_GET,
    ] {
        push_fast_cfunc_refs(refs, cf);
    }
    super::event_target::push_event_target_fast_api_refs(refs);
}

pub(crate) fn external_refs() -> Vec<v8::ExternalReference> {
    [
        ctor as Cb,
        getter as Cb,
        setter as Cb,
        method as Cb,
        it_get as Cb,
        state as Cb,
    ]
    .into_iter()
    .map(|f| v8::ExternalReference { function: f })
    .collect()
}

// ---- state layout --------------------------------------------------------

pub(crate) const S_TYPE: u32 = 0;
pub(crate) const S_TARGET: u32 = 1;
pub(crate) const S_CURRENT: u32 = 2;
pub(crate) const S_PHASE: u32 = 3;
pub(crate) const S_BUBBLES: u32 = 4;
pub(crate) const S_CANCELABLE: u32 = 5;
pub(crate) const S_COMPOSED: u32 = 6;
pub(crate) const S_PREVENTED: u32 = 7;
pub(crate) const S_STOPPED: u32 = 8;
pub(crate) const S_IMMEDIATE: u32 = 9;
pub(crate) const S_PASSIVE: u32 = 10;
pub(crate) const S_STAMP: u32 = 11;
pub(crate) const S_TRUSTED: u32 = 12;
pub(crate) const S_DISPATCHED: u32 = 13;
pub(crate) const S_DETAIL: u32 = 14;
pub(crate) const S_PATH: u32 = 15;
pub(crate) const S_PATH_DONE: u32 = 16;
pub(crate) const S_UNINITIALIZED: u32 = 17;
pub(crate) const S_WAS_DISPATCHED: u32 = 18;

/// The private-slot key under which an object carries its event state.
/// Presence of the slot IS the Event brand (unforgeable: page scripts can
/// neither create for_api symbols nor see them).
#[inline]
pub(crate) fn state_key<'a>(scope: &mut v8::PinScope<'a, '_>) -> Local<'a, v8::Private> {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let rp = fp.realm_state.get();
        if !rp.is_null() {
            // SAFETY: `fp.alive` guarantees `WebidlRealmState` is live on this isolate.
            let st = unsafe { &*rp };
            if let Some(g) = st.ev_priv_cache.borrow()[0].as_ref() {
                return Local::new(scope, g);
            }
        }
    }
    crate::realm_state::cached_ev_priv(scope, 0, b"diting#ev-state")
}

#[inline]
fn state_of_val<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    recv: Local<'a, v8::Value>,
) -> Option<Local<'a, v8::Array>> {
    let obj = Local::<v8::Object>::try_from(recv).ok()?;
    state_of(scope, obj)
}

/// An object's event state array, or None when the object is not branded.
pub(crate) fn state_of<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    obj: Local<'a, v8::Object>,
) -> Option<Local<'a, v8::Array>> {
    let key = state_key(scope);
    if let Some(arr) = obj
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        return Some(arr);
    }
    if (obj.is_proxy() || crate::dom_wrapper::has_membrane_objects(scope))
        && let Some(raw) = crate::webidl::core::dispatch::unwrap_membrane_only(scope, obj)
        && !raw.strict_equals(obj.into())
    {
        return raw
            .get_private(scope, key)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    }
    None
}

fn s<'a>(scope: &mut v8::PinScope<'a, '_>, text: &str) -> Local<'a, v8::String> {
    v8::String::new(scope, text).unwrap()
}

fn private<'a>(scope: &mut v8::PinScope<'a, '_>, name: &str) -> Local<'a, v8::Private> {
    let n = s(scope, name);
    v8::Private::for_api(scope, Some(n))
}

fn throw_type(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let m = s(scope, msg);
    let e = v8::Exception::type_error(scope, m);
    scope.throw_exception(e);
}

fn idx<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    st: Local<'a, v8::Array>,
    i: u32,
) -> Local<'a, v8::Value> {
    match st.get_index(scope, i) {
        Some(v) => v,
        None => v8::undefined(scope).into(),
    }
}

fn put<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    st: Local<'a, v8::Array>,
    i: u32,
    v: Local<'a, v8::Value>,
) {
    st.set_index(scope, i, v);
}

fn flag<'a>(scope: &mut v8::PinScope<'a, '_>, st: Local<'a, v8::Array>, i: u32) -> bool {
    idx(scope, st, i).is_true()
}

fn b<'a>(scope: &mut v8::PinScope<'a, '_>, x: bool) -> Local<'a, v8::Value> {
    v8::Boolean::new(scope, x).into()
}

// ---- interface table -----------------------------------------------------

struct Member {
    name: &'static str,
    /// The prototype carries a setter too (returnValue, cancelBubble).
    set: bool,
}

struct Method {
    name: &'static str,
    len: i32,
}

struct EventIface {
    name: &'static str,
    /// Init-dictionary type name in conversion errors ("EventInit").
    init_name: &'static str,
    /// Index of the parent in the same table.
    parent: Option<usize>,
    /// Legacy constants on the constructor AND prototype.
    consts: &'static [(&'static str, i32)],
    members: &'static [Member],
    methods: &'static [Method],
}

static EVENT: EventIface = EventIface {
    name: "Event",
    init_name: "EventInit",
    parent: None,
    consts: &[
        ("NONE", 0),
        ("CAPTURING_PHASE", 1),
        ("AT_TARGET", 2),
        ("BUBBLING_PHASE", 3),
    ],
    // Chrome order (shape.Event): attributes, constants, methods.
    members: &[
        Member {
            name: "type",
            set: false,
        },
        Member {
            name: "target",
            set: false,
        },
        Member {
            name: "currentTarget",
            set: false,
        },
        Member {
            name: "eventPhase",
            set: false,
        },
        Member {
            name: "bubbles",
            set: false,
        },
        Member {
            name: "cancelable",
            set: false,
        },
        Member {
            name: "defaultPrevented",
            set: false,
        },
        Member {
            name: "composed",
            set: false,
        },
        Member {
            name: "timeStamp",
            set: false,
        },
        Member {
            name: "srcElement",
            set: false,
        },
        Member {
            name: "returnValue",
            set: true,
        },
        Member {
            name: "cancelBubble",
            set: true,
        },
    ],
    methods: &[
        Method {
            name: "composedPath",
            len: 0,
        },
        Method {
            name: "initEvent",
            len: 1,
        },
        Method {
            name: "preventDefault",
            len: 0,
        },
        Method {
            name: "stopImmediatePropagation",
            len: 0,
        },
        Method {
            name: "stopPropagation",
            len: 0,
        },
    ],
};

static CUSTOM_EVENT: EventIface = EventIface {
    name: "CustomEvent",
    init_name: "CustomEventInit",
    parent: Some(0),
    consts: &[],
    members: &[Member {
        name: "detail",
        set: false,
    }],
    methods: &[Method {
        name: "initCustomEvent",
        len: 1,
    }],
};

static TABLE: &[&EventIface] = &[&EVENT, &CUSTOM_EVENT];

const MEMBER_BITS: i32 = 6;
fn enc(iface: usize, member: usize) -> i32 {
    ((iface as i32) << MEMBER_BITS) | member as i32
}
fn dec(d: i32) -> (usize, usize) {
    (
        (d >> MEMBER_BITS) as usize,
        (d & ((1 << MEMBER_BITS) - 1)) as usize,
    )
}

// ---- constructor ---------------------------------------------------------

crate::webidl::core::v8_util::webidl_cb!(fn ctor(scope, args) {
    // The ctor's data word is the bare table index (install), not an
    // enc(iface, member) word like the accessors/methods.
    let ii = args.data().int32_value(scope).unwrap_or(0) as usize;
    let it = TABLE[ii];
    if !args.is_construct_call() {
        throw_type(scope, &format!("Failed to construct '{}': Please use the 'new' operator, this DOM object constructor cannot be called as a function.", it.name));
        return;
    }
    if args.length() < 1 {
        throw_type(
            scope,
            &format!(
                "Failed to construct '{}': 1 argument required, but only {} present.",
                it.name,
                args.length()
            ),
        );
        return;
    }
    let a0 = args.get(0);
    if a0.is_symbol() {
        throw_type(
            scope,
            &format!(
                "Failed to construct '{}': Cannot convert a Symbol value to a string",
                it.name
            ),
        );
        return;
    }
    let Some(ty) = a0.to_string(scope) else {
        return;
    };
    // EventInit dictionary: members are read once, in lexicographic order
    // (bubbles, cancelable, composed[, detail]); null/undefined = defaults;
    // a non-object throws with the dictionary's type name.
    let mut bubbles = false;
    let mut cancelable = false;
    let mut composed = false;
    let mut detail: Local<v8::Value> = v8::null(scope).into();
    let d = args.get(1);
    if !(d.is_undefined() || d.is_null()) {
        if let Ok(dict) = Local::<v8::Object>::try_from(d) {
            let kb = crate::webidl::core::v8_util::istr(scope, b"bubbles");
            let Some(bv) = dict.get(scope, kb.into()) else {
                return;
            };
            bubbles = bv.boolean_value(scope);
            let kc = crate::webidl::core::v8_util::istr(scope, b"cancelable");
            let Some(cv) = dict.get(scope, kc.into()) else {
                return;
            };
            cancelable = cv.boolean_value(scope);
            let kp = crate::webidl::core::v8_util::istr(scope, b"composed");
            let Some(pv) = dict.get(scope, kp.into()) else {
                return;
            };
            composed = pv.boolean_value(scope);
            if it.parent.is_some() {
                let kd = crate::webidl::core::v8_util::istr(scope, b"detail");
                // `any detail = null`: undefined reads back as null.
                let Some(dv) = dict.get(scope, kd.into()) else {
                    return;
                };
                if !dv.is_undefined() {
                    detail = dv;
                }
            }
        } else {
            throw_type(
                scope,
                &format!(
                    "Failed to construct '{}': The provided value is not of type '{}'.",
                    it.name, it.init_name
                ),
            );
            return;
        }
    }
    init_event_on_obj(
        scope,
        args.this(),
        ty,
        bubbles,
        cancelable,
        composed,
        detail,
        false,
    );
});

fn event_timestamp_now(scope: &mut v8::PinScope<'_, '_>) -> f64 {
    crate::webidl::perf::perf_api::fast_event_timestamp_now(scope).unwrap_or_else(|| {
        let global = scope.get_current_context().global(scope);
        let pk = crate::webidl::core::v8_util::istr(scope, b"performance");
        let nk = crate::webidl::core::v8_util::istr(scope, b"now");
        global
            .get(scope, pk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|p| {
                p.get(scope, nk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|f| {
                        v8::tc_scope!(let tc, scope);
                        let res = f.call(tc, p.into(), &[]);
                        if tc.has_caught() {
                            diting_runtime::tc_reset_safe!(tc);
                            None
                        } else {
                            res.and_then(|n| n.number_value(tc))
                        }
                    })
            })
            .filter(|n| n.is_finite())
            .unwrap_or(0.0)
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn init_event_on_obj<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    this: Local<'a, v8::Object>,
    ty: Local<'a, v8::String>,
    bubbles: bool,
    cancelable: bool,
    composed: bool,
    detail: Local<'a, v8::Value>,
    trusted: bool,
) {
    init_event_on_obj_with_ctx(
        scope, this, ty, bubbles, cancelable, composed, detail, trusted, None,
    );
}

#[allow(clippy::too_many_arguments)]
fn init_event_on_obj_with_ctx<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    this: Local<'a, v8::Object>,
    ty: Local<'a, v8::String>,
    bubbles: bool,
    cancelable: bool,
    composed: bool,
    detail: Local<'a, v8::Value>,
    trusted: bool,
    ctx_hint: Option<Local<'a, v8::Context>>,
) {
    let now = event_timestamp_now(scope);
    let null: Local<v8::Value> = v8::null(scope).into();
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let stamp: Local<v8::Value> = v8::Number::new(scope, now).into();
    let f_false: Local<v8::Value> = b(scope, false);
    let f_true: Local<v8::Value> = b(scope, true);
    let fb: Local<v8::Value> = if bubbles { f_true } else { f_false };
    let fc: Local<v8::Value> = if cancelable { f_true } else { f_false };
    let fp: Local<v8::Value> = if composed { f_true } else { f_false };
    let ft: Local<v8::Value> = if trusted { f_true } else { f_false };
    let st = v8::Array::new_with_elements(
        scope,
        &[
            ty.into(),
            null,
            null,
            zero,
            fb,
            fc,
            fp,
            f_false,
            f_false,
            f_false,
            f_false,
            stamp,
            ft,
            f_false,
            detail,
            null,
            f_false,
            f_false,
            f_false,
        ],
    );
    let key = state_key(scope);
    this.set_private(scope, key, st.into());
    install_is_trusted_with_ctx(scope, this, ctx_hint);
}

/// Direct Rust `EventInit` reader + `Event` branding on `this`, avoiding
/// `Reflect.construct(Event, ...)` for native subclasses (`UIEvent`, `MouseEvent`,
/// `KeyboardEvent`, etc.). Returns `false` if reading a dictionary getter threw.
pub(crate) fn init_event_from_dict_on_obj<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    this: Local<'a, v8::Object>,
    ty: Local<'a, v8::String>,
    init_obj: Option<Local<'a, v8::Object>>,
) -> bool {
    let mut bubbles = false;
    let mut cancelable = false;
    let mut composed = false;
    let mut view_ctx_hint: Option<Local<'a, v8::Context>> = None;
    if let Some(dict) = init_obj {
        let kb = crate::webidl::core::v8_util::istr(scope, b"bubbles");
        let Some(bv) = dict.get(scope, kb.into()) else {
            return false;
        };
        bubbles = bv.boolean_value(scope);
        let kc = crate::webidl::core::v8_util::istr(scope, b"cancelable");
        let Some(cv) = dict.get(scope, kc.into()) else {
            return false;
        };
        cancelable = cv.boolean_value(scope);
        let kp = crate::webidl::core::v8_util::istr(scope, b"composed");
        let Some(pv) = dict.get(scope, kp.into()) else {
            return false;
        };
        composed = pv.boolean_value(scope);
        if crate::dom_wrapper::has_child_iframes(scope) {
            let kv = crate::webidl::core::v8_util::istr(scope, b"view");
            if let Some(vv) = dict.get(scope, kv.into())
                && let Ok(vo) = Local::<v8::Object>::try_from(vv)
            {
                let uw = crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, vo);
                if crate::webidl::iframe::iframe_context::is_win_xo_or_sb(scope, uw) {
                    view_ctx_hint =
                        crate::webidl::iframe::iframe_context::existing_child_context_for_win(
                            scope, uw,
                        );
                }
            }
        }
    }
    let null: Local<v8::Value> = v8::null(scope).into();
    init_event_on_obj_with_ctx(
        scope,
        this,
        ty,
        bubbles,
        cancelable,
        composed,
        null,
        false,
        view_ctx_hint,
    );
    true
}

/// Fast direct `new Event(ty, { bubbles, cancelable, composed })` allocation in
/// Rust when `globalThis.Event` has not been monkey-patched.
pub(crate) fn create_native_event_direct<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'_, v8::Object>,
    ty: Local<'a, v8::String>,
    bubbles: bool,
    cancelable: bool,
    composed: bool,
    trusted: bool,
) -> Option<Local<'a, v8::Object>> {
    let ck = crate::webidl::core::v8_util::istr(scope, b"Event");
    let live_ctor = global.get(scope, ck.into())?;
    let stashed_ctor = crate::webidl::core::v8_util::priv_get(scope, global, b"diting#ev-ctor")?;
    if !live_ctor.strict_equals(stashed_ctor) {
        return None;
    }
    let proto = crate::webidl::core::v8_util::priv_get(scope, global, b"diting#ev-proto")?;
    let obj = v8::Object::with_prototype_and_properties(scope, proto, &[], &[]);
    let null: Local<v8::Value> = v8::null(scope).into();
    init_event_on_obj(scope, obj, ty, bubbles, cancelable, composed, null, trusted);
    Some(obj)
}

/// Resolve a child iframe `v8::Context` when an `Event` is constructed for a
/// child iframe realm so `Object.getOwnPropertyDescriptor(ev, 'isTrusted').get`
/// belongs to that child context (no cross-realm `Function` leak) while staying
/// non-configurable and tamper-proof per DOM spec.
fn resolve_child_ctx_for_is_trusted<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    ctx_hint: Option<Local<'s, v8::Context>>,
) -> Option<Local<'s, v8::Context>> {
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return None;
    }
    if let Some(hint) = ctx_hint {
        return Some(hint);
    }
    let is_child_ctx = |sc: &mut v8::PinScope<'_, '_>, ctx: Local<'_, v8::Context>| -> bool {
        let g = ctx.global(sc);
        crate::webidl::iframe::iframe_context::top_global_for_child_global(sc, g).is_some()
    };
    if let Some(cctx) = this.get_creation_context(scope)
        && is_child_ctx(scope, cctx)
    {
        return Some(cctx);
    }
    let cur_g = {
        let cur = scope.get_current_context();
        v8::Global::new(scope, cur)
    };
    let cur = Local::new(scope, &cur_g);
    if is_child_ctx(scope, cur) {
        return Some(cur);
    }
    let entered_diff = {
        let cur_now = scope.get_current_context();
        let entered = scope.get_entered_or_microtask_context();
        (entered != cur_now).then(|| v8::Global::new(scope, entered))
    };
    if let Some(eg) = entered_diff {
        let entered = Local::new(scope, &eg);
        if is_child_ctx(scope, entered) {
            return Some(entered);
        }
    }
    None
}

/// Get or lazily create a `get isTrusted` getter function owned by `target_ctx`
/// (cached on `target_ctx.global()` so iframe disposal collects it cleanly with
/// zero reference retained in `RealmState` or `top_global`).
fn get_or_create_ctx_is_trusted_getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target_ctx: Local<'_, v8::Context>,
) -> Option<Local<'s, v8::Function>> {
    let cur = scope.get_current_context();
    if target_ctx == cur {
        let g = cur.global(scope);
        let pk = private(scope, "diting#ev-ctx-itget");
        if let Some(gf) = g
            .get_private(scope, pk)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            return Some(gf);
        }
        let itg = FunctionTemplate::builder_raw(it_get)
            .length(0)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build_fast(scope, FAST_EV_IS_TRUSTED_GET.as_slice());
        itg.remove_prototype();
        itg.set_class_name(s(scope, "get isTrusted"));
        let gf = itg.get_function(scope)?;
        g.set_private(scope, pk, gf.into());
        return Some(gf);
    }
    let cscope = &mut v8::ContextScope::new(scope, target_ctx);
    let g = target_ctx.global(cscope);
    let pk = private(cscope, "diting#ev-ctx-itget");
    if let Some(gf) = g
        .get_private(cscope, pk)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        return Some(gf);
    }
    let itg = FunctionTemplate::builder_raw(it_get)
        .length(0)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build_fast(cscope, FAST_EV_IS_TRUSTED_GET.as_slice());
    itg.remove_prototype();
    itg.set_class_name(s(cscope, "get isTrusted"));
    let gf = itg.get_function(cscope)?;
    g.set_private(cscope, pk, gf.into());
    Some(gf)
}

/// The [LegacyUnforgeable] isTrusted: an own getter-only accessor
/// `{e:true, c:false}` on every instance - including instances of page
/// subclasses, whose `this` the base constructor just branded.
fn install_is_trusted_with_ctx<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    this: Local<'a, v8::Object>,
    ctx_hint: Option<Local<'a, v8::Context>>,
) {
    if let Some(child_ctx) = resolve_child_ctx_for_is_trusted(scope, this, ctx_hint)
        && let Some(gf) = get_or_create_ctx_is_trusted_getter(scope, child_ctx)
    {
        let undef = v8::undefined(scope);
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), undef.into());
        desc.set_enumerable(true);
        desc.set_configurable(false);
        let name =
            v8::String::new_from_one_byte(scope, b"isTrusted", v8::NewStringType::Internalized)
                .unwrap();
        let _ = this.define_property(scope, name.into(), &desc);
        return;
    }
    let getter_opt = crate::realm_state::with_active_realm_ref(scope, |st| {
        st.ev_is_trusted_getter
            .borrow()
            .as_ref()
            .map(|g| Local::new(scope, g))
    })
    .flatten()
    .or_else(|| {
        let global = scope.get_current_context().global(scope);
        let dk = private(scope, "diting#ev-itdesc");
        let desc = global
            .get_private(scope, dk)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
        let gk = s(scope, "get");
        let gf = desc
            .get(scope, gk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
        let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
            *st.ev_is_trusted_getter.borrow_mut() = Some(v8::Global::new(scope, gf));
        });
        Some(gf)
    });
    if let Some(gf) = getter_opt {
        let undef = v8::undefined(scope);
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), undef.into());
        desc.set_enumerable(true);
        desc.set_configurable(false);
        let name =
            v8::String::new_from_one_byte(scope, b"isTrusted", v8::NewStringType::Internalized)
                .unwrap();
        let _ = this.define_property(scope, name.into(), &desc);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let dpk = private(scope, "diting#ev-dp");
    let Some(dp) = global
        .get_private(scope, dpk)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let dk = private(scope, "diting#ev-itdesc");
    let Some(desc) = global
        .get_private(scope, dk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let name = s(scope, "isTrusted");
    let u = v8::undefined(scope);
    dp.call(scope, u.into(), &[this.into(), name.into(), desc.into()]);
}

// ---- prototype accessors -------------------------------------------------

crate::webidl::core::v8_util::webidl_cb!(fn getter(scope, args, mut rv) {
    let (ii, mi) = dec(args.data().int32_value(scope).unwrap_or(0));
    let Some(st) = state_of(scope, args.this()) else {
        throw_type(scope, "Illegal invocation");
        return;
    };
    let name = TABLE[ii].members[mi].name;
    let out: Local<v8::Value> = match name {
        "type" => idx(scope, st, S_TYPE),
        "target" | "srcElement" => idx(scope, st, S_TARGET),
        "currentTarget" => idx(scope, st, S_CURRENT),
        "eventPhase" => idx(scope, st, S_PHASE),
        "bubbles" => idx(scope, st, S_BUBBLES),
        "cancelable" => idx(scope, st, S_CANCELABLE),
        "composed" => idx(scope, st, S_COMPOSED),
        "defaultPrevented" => idx(scope, st, S_PREVENTED),
        "timeStamp" => idx(scope, st, S_STAMP),
        "detail" => idx(scope, st, S_DETAIL),
        "returnValue" => {
            let v = !flag(scope, st, S_PREVENTED);
            b(scope, v)
        }
        "cancelBubble" => {
            let v = flag(scope, st, S_STOPPED);
            b(scope, v)
        }
        _ => v8::undefined(scope).into(),
    };
    rv.set(out);
});

crate::webidl::core::v8_util::webidl_cb!(fn setter(scope, args) {
    let (ii, mi) = dec(args.data().int32_value(scope).unwrap_or(0));
    let Some(st) = state_of(scope, args.this()) else {
        throw_type(scope, "Illegal invocation");
        return;
    };
    match TABLE[ii].members[mi].name {
        // Legacy pair: setting returnValue to a falsy value cancels (if
        // cancelable); setting it true does nothing.
        "returnValue" => {
            let can = flag(scope, st, S_CANCELABLE);
            let passive = flag(scope, st, S_PASSIVE);
            if !args.get(0).boolean_value(scope) && can && !passive {
                let t = b(scope, true);
                put(scope, st, S_PREVENTED, t);
            }
        }
        // Legacy IE alias: truthy stopPropagation; setting it false does
        // NOT clear the flag.
        "cancelBubble" if args.get(0).boolean_value(scope) => {
            let t = b(scope, true);
            put(scope, st, S_STOPPED, t);
        }
        _ => {}
    }
});

// ---- prototype methods ---------------------------------------------------

crate::webidl::core::v8_util::webidl_cb!(fn method(scope, args, mut rv) {
    let (ii, mi) = dec(args.data().int32_value(scope).unwrap_or(0));
    let it = TABLE[ii];
    let m = &it.methods[mi];
    let Some(st) = state_of(scope, args.this()) else {
        throw_type(scope, "Illegal invocation");
        return;
    };
    let prefix = format!("Failed to execute '{}' on '{}'", m.name, it.name);
    match m.name {
        "composedPath" => {
            let raw_path = idx(scope, st, S_PATH);
            if raw_path.is_int32() {
                let arr = raw_path
                    .int32_value(scope)
                    .and_then(|token| {
                        super::event_target_shadow::materialize_active_path(scope, token)
                    })
                    .unwrap_or_else(|| v8::Array::new(scope, 0));
                rv.set(arr.into());
                return;
            }
            let path: Local<v8::Array> = raw_path
                .try_into()
                .ok()
                .unwrap_or_else(|| v8::Array::new(scope, 0));
            if path.length() > 0 {
                // DOM §2.2: composedPath() returns a fresh Array copy each call.
                let n = path.length();
                let copy = v8::Array::new(scope, n as i32);
                for i in 0..n {
                    if let Some(el) = path.get_index(scope, i) {
                        copy.set_index(scope, i, el);
                    }
                }
                rv.set(copy.into());
                return;
            }
            // Outside a (native) dispatch the path is either fresh
            // (compute the ancestor walk, like Chrome does mid-dispatch on
            // a legacy-dispatched event) or already cleared (a dispatch
            // happened before - Chrome returns [] forever after).
            if flag(scope, st, S_PATH_DONE) {
                rv.set(v8::Array::new(scope, 0).into());
                return;
            }
            let target = idx(scope, st, S_TARGET);
            let mut nodes: Vec<Local<v8::Value>> = Vec::new();
            let mut cur = target;
            for _ in 0..4096 {
                let Ok(o) = Local::<v8::Object>::try_from(cur) else {
                    break;
                };
                nodes.push(cur);
                let pk = s(scope, "parentNode");
                cur = o
                    .get(scope, pk.into())
                    .unwrap_or_else(|| v8::null(scope).into());
                if cur.is_null() || cur.is_undefined() {
                    break;
                }
            }
            if nodes.is_empty() {
                // Fresh event (target never set): Chrome's path is [] — no
                // window appended, no walk.
                let fresh: Local<v8::Value> = v8::Array::new(scope, 0).into();
                rv.set(fresh);
                return;
            }
            let global = scope.get_current_context().global(scope);
            let wk = s(scope, "window");
            let win = global
                .get(scope, wk.into())
                .unwrap_or_else(|| v8::undefined(scope).into());
            let last_is_win = nodes.last().map(|n| n.strict_equals(win)).unwrap_or(false);
            if !win.is_undefined() && !win.is_null() && !last_is_win {
                nodes.push(win);
            }
            let arr = v8::Array::new_with_elements(scope, &nodes);
            rv.set(arr.into());
        }
        "initEvent" | "initCustomEvent" => {
            if args.length() < 1 {
                throw_type(
                    scope,
                    &format!(
                        "{prefix}: 1 argument required, but only {} present.",
                        args.length()
                    ),
                );
                return;
            }
            // The dispatch flag makes the legacy initializers inert.
            if flag(scope, st, S_DISPATCHED) {
                return;
            }
            let a0 = args.get(0);
            if a0.is_symbol() {
                throw_type(
                    scope,
                    &format!("{prefix}: Cannot convert a Symbol value to a string"),
                );
                return;
            }
            let Some(ty) = a0.to_string(scope) else {
                return;
            };
            let bv = args.get(1).boolean_value(scope);
            let cv = args.get(2).boolean_value(scope);
            let fb = b(scope, bv);
            let fc = b(scope, cv);
            let f_false = b(scope, false);
            put(scope, st, S_TYPE, ty.into());
            put(scope, st, S_BUBBLES, fb);
            put(scope, st, S_CANCELABLE, fc);
            if m.name == "initCustomEvent" {
                let d = args.get(3);
                // `any detail = null`: undefined reads back as null.
                let dv: Local<v8::Value> = if d.is_undefined() {
                    v8::null(scope).into()
                } else {
                    d
                };
                put(scope, st, S_DETAIL, dv);
            }
            put(scope, st, S_PREVENTED, f_false);
            put(scope, st, S_STOPPED, f_false);
            put(scope, st, S_IMMEDIATE, f_false);
            put(scope, st, S_UNINITIALIZED, f_false);
            put(scope, st, S_TRUSTED, f_false);
            put(scope, st, S_WAS_DISPATCHED, f_false);
            let nul: Local<v8::Value> = v8::null(scope).into();
            put(scope, st, S_TARGET, nul);
        }
        "preventDefault" => {
            let can = flag(scope, st, S_CANCELABLE);
            let passive = flag(scope, st, S_PASSIVE);
            if can && !passive {
                let t = b(scope, true);
                put(scope, st, S_PREVENTED, t);
            }
        }
        "stopPropagation" => {
            let t = b(scope, true);
            put(scope, st, S_STOPPED, t);
        }
        "stopImmediatePropagation" => {
            let t = b(scope, true);
            put(scope, st, S_STOPPED, t);
            put(scope, st, S_IMMEDIATE, t);
        }
        _ => {}
    }
});

// ---- the unforgeable isTrusted getter ------------------------------------

crate::webidl::core::v8_util::webidl_cb!(fn it_get(scope, args, mut rv) {
    let Some(st) = state_of(scope, args.this()) else {
        throw_type(scope, "Illegal invocation");
        return;
    };
    rv.set(idx(scope, st, S_TRUSTED));
});

// ---- the engine-internal state facade ------------------------------------

crate::webidl::core::v8_util::webidl_cb!(
    /// `__diting_event_state(obj, key[, value])` - the ONLY way engine JS
    /// touches event internals (target/currentTarget/phase pins in the legacy
    /// dispatchers, offset writes, propagation-flag reads). Branded objects
    /// read/write the state array; anything else falls back to plain property
    /// semantics so the legacy dispatchers keep tolerating hand-rolled event
    /// objects. The global is captured and deleted by bootstrap.js at bake
    /// time - page scripts never see it.
    fn state(scope, args, mut rv) {
    let Ok(obj) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let Some(key) = args.get(1).to_string(scope) else {
        return;
    };
    let val = args.get(2);
    let Some(st) = state_of(scope, obj) else {
        // unbranded: legacy plain-object behavior
        if val.is_undefined() {
            rv.set(
                obj.get(scope, key.into())
                    .unwrap_or_else(|| v8::undefined(scope).into()),
            );
        } else {
            obj.set(scope, key.into(), val);
        }
        return;
    };
    let i = match key.to_rust_string_lossy(scope).as_str() {
        "type" => S_TYPE,
        "target" => S_TARGET,
        "currentTarget" => S_CURRENT,
        "eventPhase" => S_PHASE,
        "bubbles" => S_BUBBLES,
        "cancelable" => S_CANCELABLE,
        "composed" => S_COMPOSED,
        "defaultPrevented" => S_PREVENTED,
        "stopped" => S_STOPPED,
        "immediateStopped" => S_IMMEDIATE,
        "inPassive" => S_PASSIVE,
        "timeStamp" => S_STAMP,
        "isTrusted" => S_TRUSTED,
        "dispatched" => S_DISPATCHED,
        "detail" => S_DETAIL,
        "path" => S_PATH,
        "pathDone" => S_PATH_DONE,
        "uninitialized" => S_UNINITIALIZED,
        "wasDispatched" => S_WAS_DISPATCHED,
        _ => return,
    };
    if val.is_undefined() {
        let cur = idx(scope, st, i);
        if i == S_PATH {
            if cur.is_int32() {
                let arr = cur
                    .int32_value(scope)
                    .and_then(|token| {
                        super::event_target_shadow::materialize_active_path(scope, token)
                    })
                    .unwrap_or_else(|| v8::Array::new(scope, 0));
                rv.set(arr.into());
            } else if cur.is_null_or_undefined() {
                rv.set(v8::Array::new(scope, 0).into());
            } else {
                rv.set(cur);
            }
        } else {
            rv.set(cur);
        }
    } else {
        put(scope, st, i, val);
        if i == S_TRUSTED && val.boolean_value(scope) {
            let f = b(scope, false);
            put(scope, st, S_WAS_DISPATCHED, f);
        }
    }
});

// ---- V8 158 Fast API callbacks (Event.prototype) -------------------------

#[inline]
fn fast_ev_bool_slot(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
    slot: u32,
    invert: bool,
) -> bool {
    diting_runtime::op_reg::guard_v8_boundary(false, || {
        // SAFETY: `options` is valid for the duration of this V8 Fast API call.
        let opts = unsafe { &*options };
        // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
        v8::callback_scope!(unsafe scope, opts);
        let Some(st) = state_of_val(scope, recv) else {
            throw_type(scope, "Illegal invocation");
            return false;
        };
        let v = flag(scope, st, slot);
        if invert { !v } else { v }
    })
}

#[inline]
fn fast_ev_void(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
    f: impl for<'s> FnOnce(&mut v8::PinScope<'s, '_>, Local<'s, v8::Array>),
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        let Some(st) = state_of_val(scope, recv) else {
            throw_type(scope, "Illegal invocation");
            return;
        };
        f(scope, st);
    });
}

unsafe extern "C" fn fast_ev_prevent_default(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_ev_void(recv, options, |scope, st| {
        if flag(scope, st, S_CANCELABLE) && !flag(scope, st, S_PASSIVE) {
            let t = b(scope, true);
            put(scope, st, S_PREVENTED, t);
        }
    });
}

unsafe extern "C" fn fast_ev_stop_propagation(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_ev_void(recv, options, |scope, st| {
        let t = b(scope, true);
        put(scope, st, S_STOPPED, t);
    });
}

unsafe extern "C" fn fast_ev_stop_immediate_propagation(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_ev_void(recv, options, |scope, st| {
        let t = b(scope, true);
        put(scope, st, S_STOPPED, t);
        put(scope, st, S_IMMEDIATE, t);
    });
}

unsafe extern "C" fn fast_ev_cancel_bubble_set(
    recv: Local<v8::Value>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_ev_void(recv, options, |scope, st| {
        if val.boolean_value(scope) {
            let t = b(scope, true);
            put(scope, st, S_STOPPED, t);
        }
    });
}

unsafe extern "C" fn fast_ev_return_value_set(
    recv: Local<v8::Value>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_ev_void(recv, options, |scope, st| {
        if !val.boolean_value(scope) && flag(scope, st, S_CANCELABLE) && !flag(scope, st, S_PASSIVE)
        {
            let t = b(scope, true);
            put(scope, st, S_PREVENTED, t);
        }
    });
}

unsafe extern "C" fn fast_ev_event_phase_get(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> i32 {
    diting_runtime::op_reg::guard_v8_boundary(0, || {
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        let Some(st) = state_of_val(scope, recv) else {
            throw_type(scope, "Illegal invocation");
            return 0;
        };
        idx(scope, st, S_PHASE).int32_value(scope).unwrap_or(0)
    })
}

const fn ev_cfunc_info(
    ret: v8::fast_api::Type,
    args: &'static [v8::fast_api::CTypeInfo],
) -> SyncCFunctionInfo {
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        ret.as_info(),
        args,
        v8::fast_api::Int64Representation::Number,
    ))
}

const ARGS_0: &[v8::fast_api::CTypeInfo] = &[
    v8::fast_api::Type::V8Value.as_info(),
    v8::fast_api::Type::CallbackOptions.as_info(),
];
const ARGS_1VAL: &[v8::fast_api::CTypeInfo] = &[
    v8::fast_api::Type::V8Value.as_info(),
    v8::fast_api::Type::V8Value.as_info(),
    v8::fast_api::Type::CallbackOptions.as_info(),
];

static INFO_EV_VOID_0: SyncCFunctionInfo = ev_cfunc_info(v8::fast_api::Type::Void, ARGS_0);
static INFO_EV_VOID_1VAL: SyncCFunctionInfo = ev_cfunc_info(v8::fast_api::Type::Void, ARGS_1VAL);
static INFO_EV_BOOL_0: SyncCFunctionInfo = ev_cfunc_info(v8::fast_api::Type::Bool, ARGS_0);
static INFO_EV_I32_0: SyncCFunctionInfo = ev_cfunc_info(v8::fast_api::Type::Int32, ARGS_0);

macro_rules! def_fast_ev_bool {
    ($($fn_name:ident => $stat_name:ident ($slot:expr, $inv:expr)),* $(,)?) => {
        $(
            unsafe extern "C" fn $fn_name(
                recv: Local<v8::Value>,
                options: *mut v8::fast_api::FastApiCallbackOptions,
            ) -> bool {
                fast_ev_bool_slot(recv, options, $slot, $inv)
            }
            static $stat_name: SyncCFunction =
                SyncCFunction::new($fn_name as *const std::ffi::c_void, &INFO_EV_BOOL_0);
        )*
    };
}

def_fast_ev_bool!(
    fast_ev_bubbles_get => FAST_EV_BUBBLES_GET (S_BUBBLES, false),
    fast_ev_cancelable_get => FAST_EV_CANCELABLE_GET (S_CANCELABLE, false),
    fast_ev_composed_get => FAST_EV_COMPOSED_GET (S_COMPOSED, false),
    fast_ev_default_prevented_get => FAST_EV_DEFAULT_PREVENTED_GET (S_PREVENTED, false),
    fast_ev_return_value_get => FAST_EV_RETURN_VALUE_GET (S_PREVENTED, true),
    fast_ev_cancel_bubble_get => FAST_EV_CANCEL_BUBBLE_GET (S_STOPPED, false),
    fast_ev_is_trusted_get => FAST_EV_IS_TRUSTED_GET (S_TRUSTED, false),
);

static FAST_EV_PREVENT_DEFAULT: SyncCFunction = SyncCFunction::new(
    fast_ev_prevent_default as *const std::ffi::c_void,
    &INFO_EV_VOID_0,
);
static FAST_EV_STOP_PROPAGATION: SyncCFunction = SyncCFunction::new(
    fast_ev_stop_propagation as *const std::ffi::c_void,
    &INFO_EV_VOID_0,
);
static FAST_EV_STOP_IMMEDIATE_PROPAGATION: SyncCFunction = SyncCFunction::new(
    fast_ev_stop_immediate_propagation as *const std::ffi::c_void,
    &INFO_EV_VOID_0,
);
static FAST_EV_CANCEL_BUBBLE_SET: SyncCFunction = SyncCFunction::new(
    fast_ev_cancel_bubble_set as *const std::ffi::c_void,
    &INFO_EV_VOID_1VAL,
);
static FAST_EV_RETURN_VALUE_SET: SyncCFunction = SyncCFunction::new(
    fast_ev_return_value_set as *const std::ffi::c_void,
    &INFO_EV_VOID_1VAL,
);
static FAST_EV_EVENT_PHASE_GET: SyncCFunction = SyncCFunction::new(
    fast_ev_event_phase_get as *const std::ffi::c_void,
    &INFO_EV_I32_0,
);

#[inline]
fn fast_event_getter_cfunc(ii: usize, name: &str) -> Option<&'static SyncCFunction> {
    if ii != 0 {
        return None;
    }
    match name {
        "bubbles" => Some(&FAST_EV_BUBBLES_GET),
        "cancelable" => Some(&FAST_EV_CANCELABLE_GET),
        "composed" => Some(&FAST_EV_COMPOSED_GET),
        "defaultPrevented" => Some(&FAST_EV_DEFAULT_PREVENTED_GET),
        "eventPhase" => Some(&FAST_EV_EVENT_PHASE_GET),
        "returnValue" => Some(&FAST_EV_RETURN_VALUE_GET),
        "cancelBubble" => Some(&FAST_EV_CANCEL_BUBBLE_GET),
        _ => None,
    }
}

#[inline]
fn fast_event_setter_cfunc(ii: usize, name: &str) -> Option<&'static SyncCFunction> {
    if ii != 0 {
        return None;
    }
    match name {
        "cancelBubble" => Some(&FAST_EV_CANCEL_BUBBLE_SET),
        "returnValue" => Some(&FAST_EV_RETURN_VALUE_SET),
        _ => None,
    }
}

#[inline]
fn fast_event_method_cfunc(ii: usize, name: &str) -> Option<&'static SyncCFunction> {
    if ii != 0 {
        return None;
    }
    match name {
        "preventDefault" => Some(&FAST_EV_PREVENT_DEFAULT),
        "stopPropagation" => Some(&FAST_EV_STOP_PROPAGATION),
        "stopImmediatePropagation" => Some(&FAST_EV_STOP_IMMEDIATE_PROPAGATION),
        _ => None,
    }
}

// ---- install -------------------------------------------------------------

pub(crate) fn install(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let mut templates: Vec<Local<FunctionTemplate>> = Vec::new();
    for (ii, it) in TABLE.iter().enumerate() {
        let t = FunctionTemplate::builder_raw(ctor)
            .data(v8::Integer::new(scope, ii as i32).into())
            .length(1)
            .build(scope);
        let name = s(scope, it.name);
        t.set_class_name(name);
        if let Some(p) = it.parent {
            t.inherit(templates[p]);
        }
        t.read_only_prototype();
        let proto = t.prototype_template(scope);
        proto.set_with_attr(
            v8::Symbol::get_to_string_tag(scope).into(),
            name.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        for (mi, m) in it.members.iter().enumerate() {
            let gb = FunctionTemplate::builder_raw(getter)
                .data(v8::Integer::new(scope, enc(ii, mi)).into())
                .length(0)
                .constructor_behavior(v8::ConstructorBehavior::Throw);
            let g = match fast_event_getter_cfunc(ii, m.name) {
                Some(cf) => gb.build_fast(scope, cf.as_slice()),
                None => gb.build(scope),
            };
            g.remove_prototype();
            g.set_class_name(s(scope, &format!("get {}", m.name)));
            let st = if m.set {
                let fb = FunctionTemplate::builder_raw(setter)
                    .data(v8::Integer::new(scope, enc(ii, mi)).into())
                    .length(1)
                    .constructor_behavior(v8::ConstructorBehavior::Throw);
                let f = match fast_event_setter_cfunc(ii, m.name) {
                    Some(cf) => fb.build_fast(scope, cf.as_slice()),
                    None => fb.build(scope),
                };
                f.remove_prototype();
                f.set_class_name(s(scope, &format!("set {}", m.name)));
                Some(f)
            } else {
                None
            };
            proto.set_accessor_property(
                s(scope, m.name).into(),
                Some(g),
                st,
                PropertyAttribute::NONE,
            );
        }
        for (cname, cval) in it.consts {
            let k = s(scope, cname);
            let v = v8::Integer::new(scope, *cval);
            t.set_with_attr(
                k.into(),
                v.into(),
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
            );
            proto.set_with_attr(
                k.into(),
                v.into(),
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
            );
        }
        for (mi, m) in it.methods.iter().enumerate() {
            let fb = FunctionTemplate::builder_raw(method)
                .data(v8::Integer::new(scope, enc(ii, mi)).into())
                .length(m.len)
                .constructor_behavior(v8::ConstructorBehavior::Throw);
            let f = match fast_event_method_cfunc(ii, m.name) {
                Some(cf) => fb.build_fast(scope, cf.as_slice()),
                None => fb.build(scope),
            };
            f.remove_prototype();
            f.set_class_name(s(scope, m.name));
            proto.set_with_attr(s(scope, m.name).into(), f.into(), PropertyAttribute::NONE);
        }
        templates.push(t);
    }
    let mut fns: Vec<Local<v8::Function>> = Vec::new();
    for (ii, it) in TABLE.iter().enumerate() {
        let f = templates[ii]
            .get_function(scope)
            .expect("template instantiates");
        if let Some(p) = it.parent {
            f.set_prototype(scope, fns[p].into());
        }
        fns.push(f);
    }
    for (ii, (it, f)) in TABLE.iter().zip(fns).enumerate() {
        let gname = s(scope, it.name);
        global.define_own_property(scope, gname.into(), f.into(), PropertyAttribute::DONT_ENUM);
        if ii == 0 {
            crate::webidl::core::v8_util::priv_set(scope, global, b"diting#ev-ctor", f.into());
            let pk = crate::webidl::core::v8_util::istr(scope, b"prototype");
            if let Some(proto) = f.get(scope, pk.into()) {
                crate::webidl::core::v8_util::priv_set(scope, global, b"diting#ev-proto", proto);
            }
        }
    }
    // The shared isTrusted getter + descriptor, and the intrinsic
    // Object.defineProperty used to stamp it per instance.
    let itg = FunctionTemplate::builder_raw(it_get)
        .length(0)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build_fast(scope, FAST_EV_IS_TRUSTED_GET.as_slice());
    itg.remove_prototype();
    itg.set_class_name(s(scope, "get isTrusted"));
    let itgf = itg
        .get_function(scope)
        .expect("isTrusted getter instantiates");
    let desc = v8::Object::new(scope);
    let k_get = s(scope, "get");
    desc.set(scope, k_get.into(), itgf.into());
    let k_enum = s(scope, "enumerable");
    let v_true = b(scope, true);
    desc.set(scope, k_enum.into(), v_true);
    let k_conf = s(scope, "configurable");
    let v_false = b(scope, false);
    desc.set(scope, k_conf.into(), v_false);
    let obj_k = s(scope, "Object");
    let obj = global
        .get(scope, obj_k.into())
        .and_then(|o| Local::<v8::Object>::try_from(o).ok());
    let dp_k = s(scope, "defineProperty");
    let dp = obj
        .and_then(|o| o.get(scope, dp_k.into()))
        .and_then(|f| Local::<v8::Function>::try_from(f).ok());
    if let Some(dp) = dp {
        let dp_p = private(scope, "diting#ev-dp");
        global.set_private(scope, dp_p, dp.into());
        let itdesc_p = private(scope, "diting#ev-itdesc");
        global.set_private(scope, itdesc_p, desc.into());
    }
    // engine-internal facade stored on v8::Private (zero globalThis slot)
    let sf = v8::Function::new_raw(scope, state as Cb).unwrap();
    let name = s(scope, "_eventState");
    sf.set_name(name);
    let pk = private(scope, "diting#g:event_state");
    global.set_private(scope, pk, sf.into());
}

/// Overwrite the `timeStamp` slot of a native `Event` instance (no-op returning
/// `false` if `obj` is not a branded `Event`).
pub(crate) fn set_event_timestamp<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    obj: Local<'_, v8::Object>,
    ts_ms: f64,
) -> bool {
    let obj = Local::new(scope, obj);
    let Some(st) = state_of(scope, obj) else {
        return false;
    };
    let stamp: Local<v8::Value> = v8::Number::new(scope, ts_ms).into();
    put(scope, st, S_STAMP, stamp);
    true
}

/// True when `obj` carries native `Event` internal state.
pub(crate) fn is_native_event<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    obj: Local<'_, v8::Object>,
) -> bool {
    let obj = Local::new(scope, obj);
    state_of(scope, obj).is_some()
}

#[cfg(test)]
mod fast_api_tests {
    #[test]
    fn event_and_event_target_fast_api_turbofan_15k_and_deopt_safety() {
        let mut vm = diting_runtime::Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            super::super::install(scope, global);
        });

        let res = vm
            .eval_string(
                r#"
            (() => {
                'use strict';

                // 1) 15,000-iteration TurboFan hot loop on ALL Event Fast API getters, setters, methods
                function hotEventLoop(n) {
                    const ev1 = new Event('click', { bubbles: true, cancelable: true, composed: true });
                    const ev2 = new Event('noop', { bubbles: false, cancelable: false, composed: false });
                    let acc = 0;
                    for (let i = 0; i < n; i++) {
                        acc += ev1.bubbles ? 1 : 0;
                        acc += ev1.cancelable ? 1 : 0;
                        acc += ev1.composed ? 1 : 0;
                        acc += ev1.eventPhase;
                        acc += ev1.isTrusted ? 10 : 0;
                        ev1.preventDefault();
                        acc += ev1.defaultPrevented ? 1 : 0;
                        acc += ev1.returnValue ? 10 : 0;
                        ev1.stopPropagation();
                        acc += ev1.cancelBubble ? 1 : 0;
                        ev1.stopImmediatePropagation();

                        ev2.preventDefault();
                        acc += ev2.defaultPrevented ? 100 : 0;
                        acc += ev2.returnValue ? 1 : 0;
                        ev2.returnValue = false;
                        acc += ev2.defaultPrevented ? 100 : 0;
                        ev2.cancelBubble = true;
                        acc += ev2.cancelBubble ? 1 : 0;
                    }
                    return acc;
                }
                const evAcc = hotEventLoop(15000);
                if (evAcc !== 15000 * 7) throw new Error('evAcc=' + evAcc);

                // Verify subclass + CustomEvent + dispatchEvent phases & cancellation
                class SubEv extends Event {}
                const sub = new SubEv('sub', { bubbles: true, cancelable: true });
                if (!sub.bubbles || !sub.cancelable || sub.defaultPrevented) {
                    throw new Error('SubEv initial flags mismatch');
                }
                sub.preventDefault();
                if (!sub.defaultPrevented || sub.returnValue !== false) {
                    throw new Error('SubEv preventDefault mismatch');
                }

                // 2) Non-Void Fast API deopt safety: 15,000 valid iterations followed by
                //    invalid / null / undefined / primitive / Proxy / revoked Proxy receivers
                const gBubbles = Object.getOwnPropertyDescriptor(Event.prototype, 'bubbles').get;
                const gCancel = Object.getOwnPropertyDescriptor(Event.prototype, 'cancelable').get;
                const gComp = Object.getOwnPropertyDescriptor(Event.prototype, 'composed').get;
                const gDefPrev = Object.getOwnPropertyDescriptor(Event.prototype, 'defaultPrevented').get;
                const gPhase = Object.getOwnPropertyDescriptor(Event.prototype, 'eventPhase').get;
                const gRetVal = Object.getOwnPropertyDescriptor(Event.prototype, 'returnValue').get;
                const sRetVal = Object.getOwnPropertyDescriptor(Event.prototype, 'returnValue').set;
                const gCanBub = Object.getOwnPropertyDescriptor(Event.prototype, 'cancelBubble').get;
                const sCanBub = Object.getOwnPropertyDescriptor(Event.prototype, 'cancelBubble').set;
                const mPrevDef = Event.prototype.preventDefault;
                const mStop = Event.prototype.stopPropagation;
                const mStopImm = Event.prototype.stopImmediatePropagation;

                const validEv = new Event('x', { bubbles: true, cancelable: true, composed: true });
                const gTrusted = Object.getOwnPropertyDescriptor(validEv, 'isTrusted').get;

                function callAllGetters(recv) {
                    let s = 0;
                    s += gBubbles.call(recv) ? 1 : 0;
                    s += gCancel.call(recv) ? 1 : 0;
                    s += gComp.call(recv) ? 1 : 0;
                    s += gDefPrev.call(recv) ? 1 : 0;
                    s += gPhase.call(recv);
                    s += gRetVal.call(recv) ? 1 : 0;
                    s += gCanBub.call(recv) ? 1 : 0;
                    s += gTrusted.call(recv) ? 1 : 0;
                    return s;
                }
                let gSum = 0;
                for (let i = 0; i < 15000; i++) gSum += callAllGetters(validEv);
                if (gSum !== 15000 * 4) throw new Error('gSum=' + gSum);

                let proxyTrapsHit = 0;
                const trapProxy = new Proxy(validEv, {
                    get() { proxyTrapsHit++; return undefined; },
                    getPrototypeOf() { proxyTrapsHit++; return Event.prototype; },
                });
                const rev = Proxy.revocable(validEv, {});
                rev.revoke();
                const badReceivers = [
                    {},
                    Object.create(Event.prototype),
                    null,
                    undefined,
                    42,
                    'str',
                    trapProxy,
                    rev.proxy,
                ];
                const allFns = [
                    gBubbles, gCancel, gComp, gDefPrev, gPhase, gRetVal, gCanBub, gTrusted,
                    sRetVal, sCanBub, mPrevDef, mStop, mStopImm,
                ];
                for (let iter = 0; iter < 15000; iter++) {
                    const bad = badReceivers[iter % badReceivers.length];
                    const fn = allFns[iter % allFns.length];
                    let threw = false;
                    try {
                        fn.call(bad, true);
                    } catch (e) {
                        threw = e instanceof TypeError;
                    }
                    if (!threw) throw new Error('expected TypeError for bad receiver idx=' + iter);
                }
                if (proxyTrapsHit !== 0) throw new Error('proxyTrapsHit=' + proxyTrapsHit);

                // Mixed valid + invalid inside a single TurboFan loop
                let mixedOk = 0;
                let mixedErr = 0;
                function mixedLoop(n) {
                    for (let i = 0; i < n; i++) {
                        const r = (i & 7) === 7 ? badReceivers[i % badReceivers.length] : validEv;
                        try {
                            if (gBubbles.call(r) && gPhase.call(r) === 0) mixedOk++;
                        } catch (e) {
                            if (e instanceof TypeError) mixedErr++;
                        }
                    }
                }
                mixedLoop(16000);
                if (mixedOk !== 14000 || mixedErr !== 2000) {
                    throw new Error('mixed=' + mixedOk + '/' + mixedErr);
                }

                // 3) 15,000-iteration TurboFan hot loop on EventTarget addEventListener/removeEventListener
                const et = new EventTarget();
                let count = 0;
                const fnA = () => { count++; };
                const fnB = () => { count += 10; };
                function hotEtLoop(n) {
                    for (let i = 0; i < n; i++) {
                        et.addEventListener('click', fnA);
                        et.addEventListener('click', fnA); // duplicate no-op
                        et.addEventListener('click', fnB, true);
                        et.addEventListener('click', fnB, { capture: false, once: false, passive: true });
                        et.removeEventListener('click', fnB, true);
                        et.removeEventListener('click', fnB, { capture: false });
                        et.removeEventListener('click', fnA);
                    }
                }
                hotEtLoop(15000);
                et.dispatchEvent(new Event('click'));
                if (count !== 0) throw new Error('leak after remove: ' + count);

                // Verify dispatch + stopPropagation / stopImmediatePropagation / preventDefault / once / handleEvent / null listener
                let optRead = 0;
                et.addEventListener('opt', null, { get capture() { optRead++; return false; } });
                et.addEventListener('opt', undefined, { get once() { optRead++; return true; } });
                if (optRead !== 2) throw new Error('options getter must run for null/undefined listener: ' + optRead);

                let log = [];
                const objListener = { handleEvent(e) { log.push('obj:' + e.type + ':' + e.eventPhase); } };
                et.addEventListener('ping', (e) => {
                    log.push('f1:' + e.eventPhase);
                    e.preventDefault();
                }, { once: true });
                et.addEventListener('ping', objListener);
                const pingEv = new Event('ping', { cancelable: true });
                const notCanceled = et.dispatchEvent(pingEv);
                if (notCanceled !== false || !pingEv.defaultPrevented || pingEv.eventPhase !== 0) {
                    throw new Error('ping dispatch mismatch');
                }
                et.dispatchEvent(new Event('ping'));
                if (log.join(',') !== 'f1:2,obj:ping:2,obj:ping:2') {
                    throw new Error('log=' + log.join(','));
                }

                // stopImmediatePropagation
                let imm = 0;
                et.addEventListener('imm', (e) => { imm += 1; e.stopImmediatePropagation(); });
                et.addEventListener('imm', () => { imm += 100; });
                et.dispatchEvent(new Event('imm'));
                if (imm !== 1) throw new Error('imm=' + imm);

                // Latin-1 (>0x7F), long (>64B), and UTF-16 event types
                let extraHits = 0;
                const longTy = 'ev-' + 'a'.repeat(80);
                const inc = () => { extraHits++; };
                et.addEventListener('café', inc);
                et.addEventListener(longTy, inc);
                et.addEventListener('点击', inc);
                et.dispatchEvent(new Event('café'));
                et.dispatchEvent(new Event(longTy));
                et.dispatchEvent(new Event('点击'));
                et.removeEventListener('café', inc);
                et.removeEventListener(longTy, inc);
                et.removeEventListener('点击', inc);
                et.dispatchEvent(new Event('café'));
                if (extraHits !== 3) throw new Error('extraHits=' + extraHits);

                // Invalid EventTarget receivers & non-object callbacks after TurboFan warmup
                const ael = EventTarget.prototype.addEventListener;
                const rel = EventTarget.prototype.removeEventListener;
                for (let i = 0; i < 100; i++) {
                    let ok1 = false, ok2 = false, ok3 = false;
                    try { ael.call({}, 'click', fnA); } catch (e) { ok1 = e instanceof TypeError; }
                    try { et.addEventListener('click', 123); } catch (e) { ok2 = e instanceof TypeError; }
                    try { rel.call({}, 'click', fnA); } catch (e) { ok3 = e instanceof TypeError; }
                    if (!ok1 || !ok2 || !ok3) throw new Error('bad ET call did not throw TypeError');
                }

                // Bare addEventListener (this === undefined -> globalThis)
                let bareHit = 0;
                const bareFn = () => { bareHit++; };
                const disp = EventTarget.prototype.dispatchEvent;
                ael.call(undefined, 'bare-fast', bareFn);
                disp.call(globalThis, new Event('bare-fast'));
                rel.call(undefined, 'bare-fast', bareFn);
                disp.call(globalThis, new Event('bare-fast'));
                if (bareHit !== 1) throw new Error('bareHit=' + bareHit);

                return 'OK';
            })()
            "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
    }
}
