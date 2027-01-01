//! Native V8 callbacks and `v8::Proxy` builders for iframe realm isolation
//! (replaces the 4 `new Function` JS blobs in `iframe_win_d1n.rs` and the
//! scope-proxy `new Function` JS blob in `iframe_proxy_d1n.rs`).

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_fn, idx_obj, istr, priv_get, priv_get_arr, priv_key_bytes,
    priv_set, prop_bool, prop_fn, prop_obj, webidl_cb,
};
use crate::webidl::core::value_families::call_method;
use crate::webidl::dom::dom_wrap_sel::{mk_ctor, mk_fn};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use v8::{Local, PropertyAttribute};

use std::cell::RefCell;

pub(crate) const PRIV_FN_REALM_WIN: &[u8] = b"diting#fnRealmWin";
pub(crate) const PRIV_CURRENT_REALM_WIN: &[u8] = b"diting#curRealmWin";

thread_local! {
    /// Per-isolate active iframe realm window stack pushed by `cb_iframe_fn_apply`
    /// and `cb_iframe_fn_construct`, eliminating 2x `v8::Object::SetPrivate` +
    /// 1x `GetPrivate` on every wrapped iframe method/constructor call.
    static CURRENT_REALM_WIN_STACK: RefCell<Vec<(usize, v8::Global<v8::Object>)>> =
        const { RefCell::new(Vec::new()) };
}

struct CurrentRealmWinGuard {
    pushed: bool,
}

impl CurrentRealmWinGuard {
    #[inline]
    fn push(scope: &mut v8::PinScope<'_, '_>, win_v: Local<'_, v8::Value>) -> Self {
        let Some(win_obj) = as_obj(win_v) else {
            return Self { pushed: false };
        };
        let iso = diting_runtime::isolate_identity(scope);
        let already_top = CURRENT_REALM_WIN_STACK.with(|st| {
            let b = st.borrow();
            b.iter()
                .rev()
                .find(|(id, _)| *id == iso)
                .is_some_and(|(_, g)| Local::new(scope, g).strict_equals(win_v))
        });
        if already_top {
            return Self { pushed: false };
        }
        let g = v8::Global::new(scope, win_obj);
        CURRENT_REALM_WIN_STACK.with(|st| st.borrow_mut().push((iso, g)));
        Self { pushed: true }
    }
}

impl Drop for CurrentRealmWinGuard {
    #[inline]
    fn drop(&mut self) {
        if self.pushed {
            CURRENT_REALM_WIN_STACK.with(|st| {
                let _ = st.borrow_mut().pop();
            });
        }
    }
}

/// Return the current settings object's `_IframeWindow` when running inside a
/// wrapped iframe constructor or static/prototype method (e.g. `iframe.Request`,
/// `iframe.Response.redirect`, `iframe.XMLHttpRequest`).
pub(crate) fn current_realm_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let iso = diting_runtime::isolate_identity(scope);
    let from_stack = CURRENT_REALM_WIN_STACK.with(|st| {
        let b = st.borrow();
        b.iter()
            .rev()
            .find(|(id, _)| *id == iso)
            .map(|(_, g)| Local::new(scope, g))
    });
    if from_stack.is_some() {
        return from_stack;
    }
    crate::webidl::core::v8_util::priv_get_obj(scope, global, PRIV_CURRENT_REALM_WIN)
}

#[inline]
fn extract_arg_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'_, v8::Array>,
    stack: &mut [Local<'s, v8::Value>; 8],
) -> Result<usize, Vec<Local<'s, v8::Value>>> {
    let len = arr.length() as usize;
    if len <= stack.len() {
        for (i, slot) in stack.iter_mut().take(len).enumerate() {
            if let Some(v) = arr.get_index(scope, i as u32) {
                *slot = v;
            }
        }
        Ok(len)
    } else {
        let mut vec = Vec::with_capacity(len);
        for i in 0..len {
            vec.push(
                arr.get_index(scope, i as u32)
                    .unwrap_or_else(|| v8::undefined(scope).into()),
            );
        }
        Err(vec)
    }
}

webidl_cb!(
    fn cb_shadow_noop() {}
);

// pack: [0] hostFn, [1] win, [2] hostGlobal, [3] proxy, [4] childProto, [5] hostProto, [6] Reflect.construct, [7] isHTMLElement
webidl_cb!(fn cb_iframe_fn_apply(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let host_fn = idx_fn(scope, pack, 0)?;
    let win_v = pack.get_index(scope, 1)?;
    let host_global_v = pack.get_index(scope, 2)?;
    let this_arg = args.get(1);
    let arg_list = args.get(2);
    let recv = if this_arg.is_null_or_undefined() {
        this_arg
    } else if this_arg.strict_equals(win_v) {
        host_global_v
    } else if let Some(o) = as_obj(this_arg) {
        if crate::dom_wrapper::dom_node_brand_fast(o).is_some() {
            this_arg
        } else {
            let unwrapped = Local::<v8::Value>::from(super::iframe_context::unwrap_iframe_win(
                scope, o,
            ));
            if unwrapped.strict_equals(win_v) {
                host_global_v
            } else {
                this_arg
            }
        }
    } else {
        this_arg
    };
    let _realm_guard = CurrentRealmWinGuard::push(scope, win_v);
    let res = if let Some(arr) = as_arr(arg_list) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let mut stack = [undef; 8];
        match extract_arg_list(scope, arr, &mut stack) {
            Ok(n) => host_fn.call(scope, recv, &stack[..n]),
            Err(vec) => host_fn.call(scope, recv, &vec),
        }
    } else if let Some(reflect) = prop_obj(scope, global, "Reflect") {
        call_method(scope, reflect, "apply", &[host_fn.into(), recv, arg_list])
    } else {
        None
    };
    rv_opt(&mut rv, res);
});

// pack[7] fast-path kinds:
//   - `v8::Array` (`diting#g:ceState` from `host_global`) or `true` => `HTMLElement`
//   - Smi `1` => native `Event`
//   - Smi `2` => native `CustomEvent`
//   - Smi `10..=17` => native UIEvent subclass (`CTOR_FAST_UIEVENT_BASE + cls_id`)
const CTOR_FAST_EVENT: i32 = 1;
const CTOR_FAST_CUSTOM_EVENT: i32 = 2;
const CTOR_FAST_UIEVENT_BASE: i32 = 10;

#[inline]
fn resolve_iframe_event_ctor_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    pack: Local<'_, v8::Array>,
    new_target: Local<'_, v8::Value>,
    same_nt: bool,
) -> Option<Local<'s, v8::Value>> {
    if same_nt {
        return pack.get_index(scope, 4).filter(|v| v.is_object());
    }
    let nto = as_obj(new_target)?;
    let pk = istr(scope, b"prototype");
    let p = nto.get(scope, pk.into())?;
    if p.is_object() {
        Some(p)
    } else {
        pack.get_index(scope, 4).filter(|v| v.is_object())
    }
}

/// Direct Rust `new Event(ty, init)` / `new CustomEvent(ty, init)` (and JS
/// subclasses via `super()`) fast path inside an iframe realm: allocates with
/// `child_proto` / `new_target.prototype` directly via Oilpan `new_event_wrapper`
/// and `init_event_on_obj` (ZERO `NewInstanceWithSideEffectType`, ZERO
/// `Reflect.construct`, ZERO `PRIV_CURRENT_REALM_WIN` swap, ZERO `PRIV_FN_REALM_WIN`).
#[inline]
fn try_fast_construct_iframe_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    pack: Local<'_, v8::Array>,
    arg_list: Local<'_, v8::Value>,
    new_target: Local<'_, v8::Value>,
    same_nt: bool,
    kind: i32,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let Some(arr) = as_arr(arg_list) else {
        return false;
    };
    let len = arr.length();
    if len < 1 {
        return false;
    }
    let Some(a0) = arr.get_index(scope, 0) else {
        return false;
    };
    let Ok(ty) = Local::<v8::String>::try_from(a0) else {
        return false;
    };
    let d_opt = if len >= 2 {
        arr.get_index(scope, 1)
            .filter(|v| !v.is_undefined() && !v.is_null())
    } else {
        None
    };
    let dict_opt = match d_opt {
        None => None,
        Some(dv) => match Local::<v8::Object>::try_from(dv) {
            Ok(dict) => Some(dict),
            Err(_) => {
                let (nm, init_nm) = if kind == CTOR_FAST_CUSTOM_EVENT {
                    ("CustomEvent", "CustomEventInit")
                } else {
                    ("Event", "EventInit")
                };
                let msg = v8_str(
                    scope,
                    &format!(
                        "Failed to construct '{nm}': The provided value is not of type '{init_nm}'."
                    ),
                );
                let te: Local<v8::Value> = idx_obj(scope, pack, 1)
                    .and_then(|win| {
                        super::iframe_context::existing_child_global_for_win(scope, win)
                            .and_then(|cg| prop_fn(scope, cg, "TypeError"))
                            .or_else(|| prop_fn(scope, win, "TypeError"))
                    })
                    .and_then(|ctor| ctor.new_instance(scope, &[msg.into()]))
                    .map(Into::into)
                    .unwrap_or_else(|| v8::Exception::type_error(scope, msg));
                scope.throw_exception(te);
                return true;
            }
        },
    };
    let Some(cp) = resolve_iframe_event_ctor_proto(scope, pack, new_target, same_nt) else {
        return false;
    };
    // Past this point user getters on `dict` may run, so never fall back.
    let mut bubbles = false;
    let mut cancelable = false;
    let mut composed = false;
    let mut detail: Option<Local<v8::Value>> = None;
    if let Some(dict) = dict_opt {
        let [kb, kc, kp, kd, _] = crate::realm_state::cached_ev_init_keys(scope);
        let Some(bv) = dict.get(scope, kb.into()) else {
            return true;
        };
        bubbles = bv.boolean_value(scope);
        let Some(cv) = dict.get(scope, kc.into()) else {
            return true;
        };
        cancelable = cv.boolean_value(scope);
        let Some(pv) = dict.get(scope, kp.into()) else {
            return true;
        };
        composed = pv.boolean_value(scope);
        if kind == CTOR_FAST_CUSTOM_EVENT {
            let Some(dv) = dict.get(scope, kd.into()) else {
                return true;
            };
            if !dv.is_undefined() && !dv.is_null() {
                detail = Some(dv);
            }
        }
    }
    let Some(obj) = crate::native::event::new_event_wrapper(scope, cp) else {
        return true;
    };
    if crate::native::event::init_event_on_obj(
        scope, obj, ty, bubbles, cancelable, composed, detail, false,
    )
    .is_some()
    {
        rv.set(obj.into());
    }
    true
}

/// Direct Rust `new UIEvent/MouseEvent/KeyboardEvent/InputEvent/FocusEvent/...`
/// fast path inside an iframe realm (zero `Reflect.construct`, zero
/// `PRIV_CURRENT_REALM_WIN`, zero `PRIV_FN_REALM_WIN`, zero `SetPrototype`).
#[inline]
fn try_fast_construct_iframe_uievent<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    pack: Local<'_, v8::Array>,
    arg_list: Local<'_, v8::Value>,
    new_target: Local<'_, v8::Value>,
    same_nt: bool,
    cls_id: usize,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let Some(arr) = as_arr(arg_list) else {
        return false;
    };
    let len = arr.length();
    if len < 1 {
        return false;
    }
    let Some(a0) = arr.get_index(scope, 0) else {
        return false;
    };
    let a1 = if len >= 2 {
        arr.get_index(scope, 1)
            .unwrap_or_else(|| v8::undefined(scope).into())
    } else {
        v8::undefined(scope).into()
    };
    let Some(proto) = resolve_iframe_event_ctor_proto(scope, pack, new_target, same_nt) else {
        return false;
    };
    let Some(obj) = crate::native::event::new_event_wrapper(scope, proto) else {
        return true;
    };
    if crate::webidl::dom::uievent_api::init_uievent_on_obj(scope, obj, cls_id, a0, a1).is_some() {
        rv.set(obj.into());
    }
    true
}

/// Direct Rust `new CustomEl()` (`super()` into iframe `HTMLElement` when not
/// in an upgrade) fast path: bypasses `Reflect.construct` (`Function::Call`),
/// `PRIV_CURRENT_REALM_WIN` swap, `wrap_new_html_elem_direct`, `SetPrototype`,
/// and `call_global("_ceSetUpgraded")`.
#[inline]
fn try_fast_construct_iframe_ce_direct(
    scope: &mut v8::PinScope<'_, '_>,
    pack: Local<'_, v8::Array>,
    new_target: Local<'_, v8::Value>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let Some(nto) = as_obj(new_target) else {
        return false;
    };
    let Some(win) = idx_obj(scope, pack, 1) else {
        return false;
    };
    let Some(ce) = prop_obj(scope, win, "customElements") else {
        return false;
    };
    let Some(ce_rid) =
        crate::webidl::dom::custom_elements::ce_registry_store::ce_registry_id_existing(scope, ce)
    else {
        return false;
    };
    let Some(def) = crate::webidl::dom::custom_elements::ce_registry_store::ce_get_def_by_ctor(
        scope, ce_rid, new_target,
    ) else {
        return false;
    };
    if def.extends.is_some() {
        return false;
    }
    let nt_proto = Local::new(scope, &def.proto);
    let Some(nid) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        h.create_element(def.name.as_ref(), "http://www.w3.org/1999/xhtml")
    })
    .filter(|&n| n >= 0) else {
        return false;
    };
    let Some(fresh_o) = crate::dom_wrapper::alloc_dom_node_packed(
        scope,
        nt_proto,
        nid,
        crate::dom_wrapper::DOM_BRAND_ELEMENT | crate::dom_wrapper::DOM_BRAND_HTML,
    ) else {
        return false;
    };
    let rid = super::iframe_proto::win_realm_id(scope, win);
    crate::dom_wrapper::wrapper_insert_weak_with_realm(scope, nid, fresh_o, rid);
    if let Some(owner_doc) = crate::dom_wrapper::iframe_fast_doc_for_rid(scope, rid)
        .map(Local::<v8::Value>::from)
        .or_else(|| get_prop(scope, ce, "_ownerDoc").filter(|v| v.is_object() && !v.is_null()))
    {
        let pk = priv_key_bytes(scope, crate::webidl::core::v8_util::PRIV_OWNER_DOC);
        let _ = fresh_o.set_private(scope, pk, owner_doc);
    }
    if def.form_associated
        && let Some(host_global) = idx_obj(scope, pack, 2)
    {
        crate::webidl::window::face::face_mark_if_needed(scope, host_global, fresh_o, nto);
    }
    crate::webidl::dom::custom_elements_core::ce_set_upgraded_with_rid(scope, nid, Some(ce_rid));
    crate::webidl::dom::custom_elements::ce_registry_store::ce_bind_node_def(
        scope, nid, ce_rid, def.def_id,
    );
    rv.set(fresh_o.into());
    true
}

// pack: [0] hostFn, [1] win, [2] hostGlobal, [3] proxy, [4] childProto, [5] hostProto, [6] Reflect.construct, [7] fastTag (ceState Array | true | 1=Event | 2=CustomEvent)
webidl_cb!(fn cb_iframe_fn_construct(scope, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let proxy_v = pack
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let arg_list = args.get(1);
    let new_target = args.get(2);
    let same_nt = new_target.strict_equals(proxy_v);

    // Fast path A: custom-element `super()` into `HTMLElement` (both upgrade via
    // `ST_UPGRADE_TARGET` AND direct `new CustomEl()` via `win.customElements._byCtor`)
    // without `Reflect.construct`, realm-win swap, or `SetPrototype`.
    if !same_nt
        && let Some(p7) = pack.get_index(scope, 7)
        && (p7.is_array() || p7.is_true())
    {
        if !crate::webidl::dom::custom_elements_core::ce_upgrade_target_definitely_null()
            && let Some(st) = as_arr(p7).or_else(|| {
                idx_obj(scope, pack, 2)
                    .and_then(|hg| priv_get_arr(scope, hg, b"diting#g:ceState"))
            })
            && let Some(upg) = st
                .get_index(scope, 0)
                .filter(|v| v.is_object() && !v.is_null())
        {
            rv.set(upg);
            return None;
        }
        if try_fast_construct_iframe_ce_direct(scope, pack, new_target, &mut rv) {
            return None;
        }
    }

    // Fast path B: direct `new Event/CustomEvent/UIEvent/MouseEvent/...` (and JS subclasses).
    if let Some(p7) = pack.get_index(scope, 7)
        && p7.is_int32()
        && let Some(kind) = p7.int32_value(scope)
    {
        if (kind == CTOR_FAST_EVENT || kind == CTOR_FAST_CUSTOM_EVENT)
            && try_fast_construct_iframe_event(scope, pack, arg_list, new_target, same_nt, kind, &mut rv)
        {
            return None;
        }
        if (CTOR_FAST_UIEVENT_BASE..CTOR_FAST_UIEVENT_BASE + 8).contains(&kind)
            && try_fast_construct_iframe_uievent(
                scope,
                pack,
                arg_list,
                new_target,
                same_nt,
                (kind - CTOR_FAST_UIEVENT_BASE) as usize,
                &mut rv,
            )
        {
            return None;
        }
    }

    let global = scope.get_current_context().global(scope);
    let host_fn = idx_fn(scope, pack, 0)?;
    let win_v = pack.get_index(scope, 1)?;
    let _realm_guard = CurrentRealmWinGuard::push(scope, win_v);
    let constructed: Option<Local<v8::Value>> = if same_nt
        && let Some(arr) = as_arr(arg_list)
    {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let mut stack = [undef; 8];
        match extract_arg_list(scope, arr, &mut stack) {
            Ok(n) => host_fn.new_instance(scope, &stack[..n]).map(Into::into),
            Err(vec) => host_fn.new_instance(scope, &vec).map(Into::into),
        }
    } else {
        let eff_nt: Local<v8::Value> = if same_nt { host_fn.into() } else { new_target };
        if let Some(rc) = idx_fn(scope, pack, 6) {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            rc.call(scope, undef, &[host_fn.into(), arg_list, eff_nt])
        } else if let Some(reflect) = prop_obj(scope, global, "Reflect") {
            call_method(
                scope,
                reflect,
                "construct",
                &[host_fn.into(), arg_list, eff_nt],
            )
        } else {
            None
        }
    };
    drop(_realm_guard);
    if let Some(res) = constructed {
        if let Some(res_obj) = as_obj(res) {
            if !res_obj.is_proxy() {
                let pk_fn = priv_key_bytes(scope, PRIV_FN_REALM_WIN);
                let _ = res_obj.set_private(scope, pk_fn, win_v);
            } else {
                priv_set(scope, res_obj, PRIV_FN_REALM_WIN, win_v);
            }
            if same_nt
                && let Some(cp) = pack.get_index(scope, 4).filter(|v| v.is_object())
                && let Some(cur_p) = res_obj.get_prototype(scope)
                && !cur_p.strict_equals(cp)
                && let Some(host_p) = pack
                    .get_index(scope, 5)
                    .filter(|v| v.is_object())
                    .or_else(|| get_prop(scope, host_fn.into(), "prototype"))
                && cur_p.strict_equals(host_p)
            {
                let _ = res_obj.set_prototype(scope, cp);
            }
        }
        rv.set(res);
    }
});

pub(crate) fn wrap_iframe_fn_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_global: Local<'_, v8::Object>,
    host_fn: Local<'_, v8::Function>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    wrap_iframe_fn_native_inner(scope, host_global, host_fn, win, true)
}

fn wrap_iframe_fn_native_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_global: Local<'_, v8::Object>,
    host_fn: Local<'_, v8::Function>,
    win: Local<'_, v8::Object>,
    wrap_static_fns: bool,
) -> Option<Local<'s, v8::Value>> {
    let obj_ctor = prop_obj(scope, host_global, "Object")?;
    let reflect = prop_obj(scope, host_global, "Reflect")?;
    let host_fn_obj: Local<v8::Object> = host_fn.into();
    let pk = v8_str(scope, "prototype");
    let has_proto = host_fn_obj
        .has_own_property(scope, pk.into())
        .unwrap_or(false);
    let is_proxy_ctor = get_prop(scope, host_global, "Proxy")
        .is_some_and(|pv| Local::<v8::Value>::from(host_fn).strict_equals(pv));

    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let mut child_proto_opt: Option<(Local<v8::Object>, Local<v8::Object>)> = None;
    let shadow: Local<v8::Object> = if has_proto {
        let s = mk_ctor(scope, cb_shadow_noop, "", 0, undef);
        if let Some(pd) = call_method(
            scope,
            obj_ctor,
            "getOwnPropertyDescriptor",
            &[host_fn_obj.into(), pk.into()],
        )
        .and_then(as_obj)
        {
            let vk = v8_str(scope, "value");
            if pd.has(scope, vk.into()).unwrap_or(false)
                && let Some(pval) = get_prop(scope, pd, "value")
            {
                let eff_pval: Local<v8::Value> = if let Some(hp) = as_obj(pval) {
                    let cp = super::iframe_proto::win_child_proto(scope, host_global, win, hp);
                    child_proto_opt = Some((hp, cp));
                    cp.into()
                } else {
                    pval
                };
                let writable = prop_bool(scope, pd, "writable");
                let attrs = if !writable {
                    PropertyAttribute::DONT_ENUM
                        | PropertyAttribute::DONT_DELETE
                        | PropertyAttribute::READ_ONLY
                } else {
                    PropertyAttribute::DONT_ENUM | PropertyAttribute::DONT_DELETE
                };
                v8::tc_scope!(let tc, scope);
                let ok = s
                    .define_own_property(tc, pk.into(), eff_pval, attrs)
                    .unwrap_or(false);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
                if !ok {
                    set_prop(tc, s.into(), "prototype", eff_pval);
                }
            }
        }
        s.into()
    } else if is_proxy_ctor {
        let base = mk_ctor(scope, cb_shadow_noop, "", 0, undef);
        call_method(scope, base.into(), "bind", &[])
            .and_then(as_obj)
            .unwrap_or_else(|| base.into())
    } else {
        mk_fn(scope, cb_shadow_noop, "", 0, undef).into()
    };

    for prop in ["name", "length"] {
        let k = v8_str(scope, prop);
        if let Some(desc) = call_method(
            scope,
            obj_ctor,
            "getOwnPropertyDescriptor",
            &[host_fn_obj.into(), k.into()],
        )
        .and_then(as_obj)
        {
            let vk = v8_str(scope, "value");
            if desc.has(scope, vk.into()).unwrap_or(false)
                && let Some(val) = get_prop(scope, desc, "value")
            {
                v8::tc_scope!(let tc, scope);
                let _ = shadow.define_own_property(
                    tc,
                    k.into(),
                    val,
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
    }

    if let Some(keys) =
        call_method(scope, reflect, "ownKeys", &[host_fn_obj.into()]).and_then(as_arr)
    {
        for i in 0..keys.length() {
            let Some(k) = keys.get_index(scope, i) else {
                continue;
            };
            if k.is_string() {
                let ks = k.to_rust_string_lossy(scope);
                if matches!(
                    ks.as_str(),
                    "prototype" | "name" | "length" | "arguments" | "caller"
                ) {
                    continue;
                }
            }
            if let Some(d) = call_method(
                scope,
                obj_ctor,
                "getOwnPropertyDescriptor",
                &[host_fn_obj.into(), k],
            )
            .and_then(as_obj)
            {
                if wrap_static_fns
                    && let Some(fv) = get_prop(scope, d, "value").and_then(as_fn)
                    && let Some(wf) =
                        wrap_iframe_fn_native_inner(scope, host_global, fv, win, false)
                {
                    set_prop(scope, d, "value", wf);
                }
                v8::tc_scope!(let tc, scope);
                let _ = call_method(
                    tc,
                    obj_ctor,
                    "defineProperty",
                    &[shadow.into(), k, d.into()],
                );
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
    }
    let _ = shadow.set_prototype(scope, host_fn.into());
    if child_proto_opt.is_some() {
        let tr = v8::Boolean::new(scope, true);
        let ik = v8_str(scope, "_isChildRealmCtor");
        v8::tc_scope!(let tc, scope);
        let _ = shadow.define_own_property(
            tc,
            ik.into(),
            tr.into(),
            PropertyAttribute::READ_ONLY
                | PropertyAttribute::DONT_ENUM
                | PropertyAttribute::DONT_DELETE,
        );
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }

    let host_fn_val: Local<v8::Value> = host_fn.into();
    let is_htmlelem_ctor =
        get_prop(scope, host_global, "HTMLElement").is_some_and(|hv| host_fn_val.strict_equals(hv));
    let native_ev_ctor = priv_get(scope, host_global, b"diting#ev-ctor");
    let is_event_ctor = native_ev_ctor
        .as_ref()
        .is_some_and(|ev| host_fn_val.strict_equals(*ev));
    let is_custom_event_ctor = !is_event_ctor
        && native_ev_ctor.is_some_and(|ev| {
            get_prop(scope, host_global, "CustomEvent")
                .is_some_and(|cev| host_fn_val.strict_equals(cev))
                && host_fn
                    .get_prototype(scope)
                    .is_some_and(|p| p.strict_equals(ev))
        });
    let pack = v8::Array::new(scope, 8);
    let _ = pack.set_index(scope, 0, host_fn.into());
    let _ = pack.set_index(scope, 1, win.into());
    let _ = pack.set_index(scope, 2, host_global.into());
    if let Some((hp, cp)) = child_proto_opt {
        let _ = pack.set_index(scope, 4, cp.into());
        let _ = pack.set_index(scope, 5, hp.into());
    }
    if let Some(rc) = get_prop(scope, reflect, "construct").and_then(as_fn) {
        let _ = pack.set_index(scope, 6, rc.into());
    }
    if is_htmlelem_ctor {
        if let Some(ce_st) = priv_get_arr(scope, host_global, b"diting#g:ceState") {
            let _ = pack.set_index(scope, 7, ce_st.into());
        } else {
            let tr = v8::Boolean::new(scope, true);
            let _ = pack.set_index(scope, 7, tr.into());
        }
    } else if is_event_ctor {
        let k = v8::Integer::new(scope, CTOR_FAST_EVENT);
        let _ = pack.set_index(scope, 7, k.into());
    } else if is_custom_event_ctor {
        let k = v8::Integer::new(scope, CTOR_FAST_CUSTOM_EVENT);
        let _ = pack.set_index(scope, 7, k.into());
    } else if let Some(ui_cls) =
        crate::webidl::dom::uievent_api::native_uievent_cls_id(scope, host_global, host_fn_val)
    {
        let k = v8::Integer::new(scope, CTOR_FAST_UIEVENT_BASE + ui_cls as i32);
        let _ = pack.set_index(scope, 7, k.into());
    }

    let traps = v8::Object::new(scope);
    let apply_f = mk_fn(scope, cb_iframe_fn_apply, "apply", 3, pack.into());
    set_prop(scope, traps, "apply", apply_f.into());
    if has_proto || is_proxy_ctor {
        let ctor_f = mk_fn(scope, cb_iframe_fn_construct, "construct", 3, pack.into());
        set_prop(scope, traps, "construct", ctor_f.into());
    }
    let proxy = v8::Proxy::new(scope, shadow, traps)?;
    let _ = pack.set_index(scope, 3, proxy.into());
    if let Some((hp, cp)) = child_proto_opt
        && get_prop(scope, hp, "constructor")
            .is_some_and(|c| c.strict_equals(Local::<v8::Value>::from(host_fn)))
    {
        super::iframe_proto::set_child_proto_ctor_if_not_busy(scope, cp, proxy.into());
    }

    priv_set(scope, shadow, PRIV_FN_REALM_WIN, win.into());
    Some(proxy.into())
}

fn cb_iframe_lazy_global(
    scope: &mut v8::PinScope<'_, '_>,
    _key: Local<v8::Name>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) {
    let Some(pack) = as_arr(args.data()) else {
        return;
    };
    let Some(host_fn) = idx_fn(scope, pack, 0) else {
        return;
    };
    let Some(win) = idx_obj(scope, pack, 1) else {
        return;
    };
    let Some(host_global) = idx_obj(scope, pack, 2) else {
        return;
    };
    let Some(host_ctx) = host_global.get_creation_context(scope) else {
        return;
    };
    let cscope = &mut v8::ContextScope::new(scope, host_ctx);
    if let Some(wrapped) = wrap_iframe_fn_native(cscope, host_global, host_fn, win) {
        rv.set(wrapped);
    } else {
        rv.set(host_fn.into());
    }
}

pub(crate) fn install_lazy_iframe_fn(
    scope: &mut v8::PinScope<'_, '_>,
    host_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    host_fn: Local<'_, v8::Function>,
    name_k: Local<'_, v8::Name>,
    attrs: PropertyAttribute,
) {
    let pack = v8::Array::new(scope, 3);
    let _ = pack.set_index(scope, 0, host_fn.into());
    let _ = pack.set_index(scope, 1, win.into());
    let _ = pack.set_index(scope, 2, host_global.into());
    v8::tc_scope!(let tc, scope);
    let _ = win.set_lazy_data_property_with_data(
        tc,
        name_k,
        cb_iframe_lazy_global,
        pack.into(),
        attrs,
        v8::SideEffectType::HasNoSideEffect,
        v8::SideEffectType::HasSideEffect,
    );
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

// pack: [0] hostCtor, [1] childProto, [2] childCtor, [3] ifaceName
webidl_cb!(fn cb_child_dom_ex_ctor(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let host_de = idx_fn(scope, pack, 0)?;
    let child_proto = pack.get_index(scope, 1)?;
    let self_ctor = pack.get_index(scope, 2)?;
    let iface_name = pack
        .get_index(scope, 3)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "DOMException".to_string());
    let nt = args.new_target();
    if nt.is_undefined() {
        let m = v8_str(
            scope,
            &format!("Failed to construct '{iface_name}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."),
        );
        let te = v8::Exception::type_error(scope, m);
        scope.throw_exception(te);
        return None;
    }
    let reflect = prop_obj(scope, global, "Reflect")?;
    let arg_arr = v8::Array::new(scope, args.length());
    for i in 0..args.length() {
        let _ = arg_arr.set_index(scope, i as u32, args.get(i));
    }
    let inst = call_method(
        scope,
        reflect,
        "construct",
        &[host_de.into(), arg_arr.into()],
    )
    .and_then(as_obj)?;
    let target_proto = if nt.strict_equals(self_ctor) {
        child_proto
    } else {
        as_obj(nt)
            .and_then(|o| get_prop(scope, o, "prototype"))
            .filter(|v| v.boolean_value(scope))
            .unwrap_or(child_proto)
    };
    let _ = inst.set_prototype(scope, target_proto);
    rv.set(inst.into());
});

pub(super) fn build_child_subproto_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    iface_name: &str,
    arity: i32,
) -> Option<Local<'s, v8::Value>> {
    let host_ctor = prop_fn(scope, host_global, iface_name)?;
    let host_ctor_obj: Local<v8::Object> = host_ctor.into();
    let host_proto = get_prop(scope, host_ctor_obj, "prototype").and_then(as_obj)?;
    let child_proto = super::iframe_proto::win_child_proto(scope, host_global, win, host_proto);
    let pack = v8::Array::new(scope, 4);
    let _ = pack.set_index(scope, 0, host_ctor.into());
    let _ = pack.set_index(scope, 1, child_proto.into());
    let name_v = v8_str(scope, iface_name);
    let _ = pack.set_index(scope, 3, name_v.into());
    let child_ctor = mk_ctor(scope, cb_child_dom_ex_ctor, iface_name, arity, pack.into());
    let _ = pack.set_index(scope, 2, child_ctor.into());
    let tr = v8::Boolean::new(scope, true);
    v8::tc_scope!(let tc, scope);
    let ik = istr(tc, b"_isChildRealmCtor");
    let _ = child_ctor.define_own_property(
        tc,
        ik.into(),
        tr.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    super::iframe_proto::set_child_proto_ctor_if_not_busy(tc, child_proto, child_ctor.into());
    super::iframe_proto::mark_win_free_ctor(tc, child_ctor.into(), child_proto);
    let pk = istr(tc, b"prototype");
    let _ = child_ctor.define_own_property(
        tc,
        pk.into(),
        child_proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
    Some(child_ctor.into())
}

pub(super) fn build_child_dom_ex_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let obj_ctor = prop_obj(scope, host_global, "Object")?;
    let reflect = prop_obj(scope, host_global, "Reflect")?;
    let host_de = prop_fn(scope, host_global, "DOMException")?;
    let host_de_obj: Local<v8::Object> = host_de.into();
    let host_de_proto = get_prop(scope, host_de_obj, "prototype").and_then(as_obj)?;
    let child_de_proto =
        super::iframe_proto::win_child_proto(scope, host_global, win, host_de_proto);
    let pack = v8::Array::new(scope, 3);
    let _ = pack.set_index(scope, 0, host_de.into());
    let _ = pack.set_index(scope, 1, child_de_proto.into());
    let child_de_ctor = mk_ctor(scope, cb_child_dom_ex_ctor, "DOMException", 0, pack.into());
    let _ = pack.set_index(scope, 2, child_de_ctor.into());
    if let Some(ckeys) =
        call_method(scope, reflect, "ownKeys", &[host_de_obj.into()]).and_then(as_arr)
    {
        for i in 0..ckeys.length() {
            let Some(ck) = ckeys.get_index(scope, i) else {
                continue;
            };
            if ck.is_string() {
                let s = ck.to_rust_string_lossy(scope);
                if matches!(
                    s.as_str(),
                    "prototype" | "name" | "length" | "arguments" | "caller"
                ) {
                    continue;
                }
            }
            if let Some(cd) = call_method(
                scope,
                obj_ctor,
                "getOwnPropertyDescriptor",
                &[host_de_obj.into(), ck],
            )
            .filter(|v| v.is_object())
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(
                    tc,
                    obj_ctor,
                    "defineProperty",
                    &[child_de_ctor.into(), ck, cd],
                );
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
    }
    let tr = v8::Boolean::new(scope, true);
    v8::tc_scope!(let tc, scope);
    let lk = istr(tc, b"length");
    let z = v8::Integer::new(tc, 0);
    let _ = child_de_ctor.define_own_property(
        tc,
        lk.into(),
        z.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    let nk = istr(tc, b"name");
    let nv = istr(tc, b"DOMException");
    let _ = child_de_ctor.define_own_property(
        tc,
        nk.into(),
        nv.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    let ik = istr(tc, b"_isChildRealmCtor");
    let _ = child_de_ctor.define_own_property(
        tc,
        ik.into(),
        tr.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    super::iframe_proto::set_child_proto_ctor_if_not_busy(tc, child_de_proto, child_de_ctor.into());
    super::iframe_proto::mark_win_free_ctor(tc, child_de_ctor.into(), child_de_proto);
    let pk = istr(tc, b"prototype");
    let _ = child_de_ctor.define_own_property(
        tc,
        pk.into(),
        child_de_proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
    Some(child_de_ctor.into())
}

pub(super) fn build_child_trusted_types<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let tt_proto = prop_obj(scope, host_global, "TrustedTypePolicyFactory")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let child_tt_proto = super::iframe_proto::win_child_proto(scope, host_global, win, tt_proto);
    Some(v8::Object::with_prototype_and_properties(scope, child_tt_proto.into(), &[], &[]).into())
}

pub(super) fn build_child_img_audio_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    ctor_name: &str,
    proto_ctor: &str,
    cb: v8::FunctionCallback,
) -> Option<Local<'s, v8::Value>> {
    let win_l = Local::new(scope, win);
    let c = v8::Function::builder_raw(cb)
        .data(win_l.into())
        .length(0)
        .build(scope)?;
    let nm = v8_str(scope, ctor_name);
    c.set_name(nm);
    if let Some(hp) = prop_obj(scope, host_global, proto_ctor)
        .and_then(|pc| get_prop(scope, pc, "prototype"))
        .and_then(as_obj)
    {
        let cp = super::iframe_proto::win_child_proto(scope, host_global, win, hp);
        let co: Local<v8::Object> = c.into();
        set_prop(scope, co, "prototype", cp.into());
    }
    Some(c.into())
}

pub(super) fn build_child_css_stylesheet_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let dobj = prop_obj(scope, win, "document")?;
    let wm_v = crate::webidl::core::v8_util::priv_get(scope, host_global, b"diting#g:ssWmSlot")
        .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
    let pair = v8::Array::new(scope, 2);
    let _ = pair.set_index(scope, 0, wm_v);
    let _ = pair.set_index(scope, 1, dobj.into());
    let css_ctor = crate::webidl::dom::dom_wrap_sel::mk_ctor(
        scope,
        crate::webidl::cssom::cssom_sheets::cb_css_stylesheet_ctor,
        "CSSStyleSheet",
        0,
        pair.into(),
    );
    if let Some(main_proto) = prop_obj(scope, host_global, "CSSStyleSheet")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        let sub_proto = super::iframe_proto::win_child_proto(scope, host_global, win, main_proto);
        super::iframe_proto::set_child_proto_ctor_if_not_busy(scope, sub_proto, css_ctor.into());
        let pk = istr(scope, b"prototype");
        let _ = css_ctor.set(scope, pk.into(), sub_proto.into());
    }
    Some(css_ctor.into())
}

pub(super) fn build_child_css_illegal_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    css_iface: &str,
) -> Option<Local<'s, v8::Value>> {
    let main_proto = prop_obj(scope, host_global, css_iface)
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let sub_ctor = crate::webidl::finalize::finalize_window::make_native_fn(
        scope,
        super::iframe_win::cb_iframe_css_illegal_ctor,
        css_iface,
        0,
        None,
    )?;
    let sub_proto = super::iframe_proto::win_child_proto(scope, host_global, win, main_proto);
    let tr = v8::Boolean::new(scope, true);
    let ik = istr(scope, b"_isChildRealmCtor");
    let _ = sub_ctor.define_own_property(
        scope,
        ik.into(),
        tr.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    super::iframe_proto::set_child_proto_ctor_if_not_busy(scope, sub_proto, sub_ctor.into());
    super::iframe_proto::mark_win_free_ctor(scope, sub_ctor.into(), sub_proto);
    let pk = istr(scope, b"prototype");
    let _ = sub_ctor.define_own_property(
        scope,
        pk.into(),
        sub_proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    Some(sub_ctor.into())
}

fn install_child_subproto_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    host_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    iface_name: &str,
    arity: i32,
) {
    if let Some(child_ctor) = build_child_subproto_ctor(scope, host_global, win, iface_name, arity)
    {
        v8::tc_scope!(let tc, scope);
        let wk = v8_str(tc, iface_name);
        let _ = win.define_own_property(tc, wk.into(), child_ctor, PropertyAttribute::DONT_ENUM);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

pub(crate) fn install_iframe_globals_native(
    scope: &mut v8::PinScope<'_, '_>,
    host_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    fg: Local<'_, v8::Array>,
) {
    let Some(obj_ctor) = prop_obj(scope, host_global, "Object") else {
        return;
    };
    let Some(reflect) = prop_obj(scope, host_global, "Reflect") else {
        return;
    };
    let tr = v8::Boolean::new(scope, true);

    // 1. Per-iframe DOMException constructor + isolated realm prototype
    if let Some(host_de) = prop_fn(scope, host_global, "DOMException") {
        let host_de_obj: Local<v8::Object> = host_de.into();
        if let Some(host_de_proto) = get_prop(scope, host_de_obj, "prototype").and_then(as_obj) {
            let child_de_proto =
                super::iframe_proto::win_child_proto(scope, host_global, win, host_de_proto);
            let pack = v8::Array::new(scope, 3);
            let _ = pack.set_index(scope, 0, host_de.into());
            let _ = pack.set_index(scope, 1, child_de_proto.into());
            let child_de_ctor =
                mk_ctor(scope, cb_child_dom_ex_ctor, "DOMException", 0, pack.into());
            let _ = pack.set_index(scope, 2, child_de_ctor.into());
            if let Some(ckeys) =
                call_method(scope, reflect, "ownKeys", &[host_de_obj.into()]).and_then(as_arr)
            {
                for i in 0..ckeys.length() {
                    let Some(ck) = ckeys.get_index(scope, i) else {
                        continue;
                    };
                    if ck.is_string() {
                        let s = ck.to_rust_string_lossy(scope);
                        if matches!(
                            s.as_str(),
                            "prototype" | "name" | "length" | "arguments" | "caller"
                        ) {
                            continue;
                        }
                    }
                    if let Some(cd) = call_method(
                        scope,
                        obj_ctor,
                        "getOwnPropertyDescriptor",
                        &[host_de_obj.into(), ck],
                    )
                    .filter(|v| v.is_object())
                    {
                        v8::tc_scope!(let tc, scope);
                        let _ = call_method(
                            tc,
                            obj_ctor,
                            "defineProperty",
                            &[child_de_ctor.into(), ck, cd],
                        );
                        if tc.has_caught() {
                            diting_runtime::tc_reset_safe!(tc);
                        }
                    }
                }
            }
            {
                v8::tc_scope!(let tc, scope);
                let lk = v8_str(tc, "length");
                let z = v8::Integer::new(tc, 0);
                let _ = child_de_ctor.define_own_property(
                    tc,
                    lk.into(),
                    z.into(),
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
                let nk = v8_str(tc, "name");
                let nv = v8_str(tc, "DOMException");
                let _ = child_de_ctor.define_own_property(
                    tc,
                    nk.into(),
                    nv.into(),
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
                let ik = v8_str(tc, "_isChildRealmCtor");
                let _ = child_de_ctor.define_own_property(
                    tc,
                    ik.into(),
                    tr.into(),
                    PropertyAttribute::READ_ONLY
                        | PropertyAttribute::DONT_ENUM
                        | PropertyAttribute::DONT_DELETE,
                );
                super::iframe_proto::set_child_proto_ctor_if_not_busy(
                    tc,
                    child_de_proto,
                    child_de_ctor.into(),
                );
                super::iframe_proto::mark_win_free_ctor(tc, child_de_ctor.into(), child_de_proto);
                let pk = v8_str(tc, "prototype");
                let _ = child_de_ctor.define_own_property(
                    tc,
                    pk.into(),
                    child_de_proto.into(),
                    PropertyAttribute::READ_ONLY
                        | PropertyAttribute::DONT_ENUM
                        | PropertyAttribute::DONT_DELETE,
                );
                let wk = v8_str(tc, "DOMException");
                let _ = win.define_own_property(
                    tc,
                    wk.into(),
                    child_de_ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
    }

    // 2. Per-iframe isolated TrustedTypePolicyFactory so iframe policies and
    // CSP metadata do not collide with the parent window's `trustedTypes`.
    if let Some(tt_proto) = prop_obj(scope, host_global, "TrustedTypePolicyFactory")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        let child_tt_proto =
            super::iframe_proto::win_child_proto(scope, host_global, win, tt_proto);
        let isolated =
            v8::Object::with_prototype_and_properties(scope, child_tt_proto.into(), &[], &[]);
        let tk = v8_str(scope, "trustedTypes");
        v8::tc_scope!(let tc, scope);
        let _ = win.define_own_property(tc, tk.into(), isolated.into(), PropertyAttribute::NONE);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }

    // 2c. Per-iframe `MessageEvent` and `Blob` constructors with distinct
    // isolated realm prototypes.
    install_child_subproto_ctor(scope, host_global, win, "MessageEvent", 1);
    install_child_subproto_ctor(scope, host_global, win, "Blob", 0);

    // 2d. Per-iframe `Image` and `Audio` constructors bound to `win` so
    // `new Image()` / `new Audio()` inside async/microtask continuations
    // still create elements owned by this iframe's document & CSP.
    for (ctor_name, proto_ctor, cb) in [
        (
            "Image",
            "HTMLImageElement",
            crate::webidl::html::htmlelem_img_win::cb_image_ctor as v8::FunctionCallback,
        ),
        (
            "Audio",
            "HTMLAudioElement",
            crate::webidl::html::htmlelem_img_win::cb_audio_ctor as v8::FunctionCallback,
        ),
    ] {
        if let Some(c) = v8::Function::builder_raw(cb)
            .data(win.into())
            .length(0)
            .build(scope)
        {
            let nm = v8_str(scope, ctor_name);
            c.set_name(nm);
            if let Some(hp) = prop_obj(scope, host_global, proto_ctor)
                .and_then(|pc| get_prop(scope, pc, "prototype"))
                .and_then(as_obj)
            {
                let cp = super::iframe_proto::win_child_proto(scope, host_global, win, hp);
                let co: Local<v8::Object> = c.into();
                set_prop(scope, co, "prototype", cp.into());
            }
            v8::tc_scope!(let tc, scope);
            let k = v8_str(tc, ctor_name);
            let _ = win.define_own_property(tc, k.into(), c.into(), PropertyAttribute::DONT_ENUM);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
    }

    // 3. Copy & lazily wrap snapshot frame globals
    for i in 0..fg.length() {
        let Some(entry) = idx_arr(scope, fg, i) else {
            continue;
        };
        let (Some(k), Some(d_val)) = (entry.get_index(scope, 0), entry.get_index(scope, 1)) else {
            continue;
        };
        if k.is_string() {
            let ks = k.to_rust_string_lossy(scope);
            if matches!(
                ks.as_str(),
                "onerror"
                    | "trustedTypes"
                    | "CSSStyleSheet"
                    | "Text"
                    | "Comment"
                    | "DOMParser"
                    | "CSSStyleDeclaration"
                    | "CSSRule"
                    | "CSSStyleRule"
                    | "performance"
            ) {
                continue;
            }
        }
        if win.has(scope, k).unwrap_or(true) {
            continue;
        }
        let Some(d) = as_obj(d_val) else {
            continue;
        };
        if let Some(fn_val) = get_prop(scope, d, "value").and_then(as_fn) {
            let mut attrs = PropertyAttribute::NONE;
            if !prop_bool(scope, d, "writable") {
                attrs = attrs | PropertyAttribute::READ_ONLY;
            }
            if !prop_bool(scope, d, "enumerable") {
                attrs = attrs | PropertyAttribute::DONT_ENUM;
            }
            if !prop_bool(scope, d, "configurable") {
                attrs = attrs | PropertyAttribute::DONT_DELETE;
            }
            if let Ok(name_k) = Local::<v8::Name>::try_from(k) {
                install_lazy_iframe_fn(scope, host_global, win, fn_val, name_k, attrs);
            }
        } else {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, obj_ctor, "defineProperty", &[win.into(), k, d.into()]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Text / Comment iframe constructor proxy (replaces __diting_mkIframeDocCtor)
// ---------------------------------------------------------------------------

// pack: [0] win, [1] proxy, [2] base_ctor, [3] child_proto (optional)
webidl_cb!(fn cb_iframe_doc_ctor_construct(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let win = idx_obj(scope, pack, 0)?;
    let proxy_v = pack
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let base_ctor = pack
        .get_index(scope, 2)
        .unwrap_or_else(|| args.get(0));
    let arg_list = args.get(1);
    let nt = args.get(2);
    let eff_nt = if nt.strict_equals(proxy_v) {
        base_ctor
    } else {
        nt
    };
    let reflect = prop_obj(scope, global, "Reflect")?;
    let n = call_method(scope, reflect, "construct", &[base_ctor, arg_list, eff_nt])?;
    if nt.strict_equals(proxy_v)
        && let Some(no) = as_obj(n)
        && let Some(cp) = pack.get_index(scope, 3).filter(|v| v.is_object())
    {
        let _ = no.set_prototype(scope, cp);
    }
    if let Some(doc) = get_prop(scope, win, "document") {
        crate::webidl::core::v8_util::owner_doc_set(scope, global, n, doc);
    }
    rv.set(n);
});

pub(crate) fn make_iframe_doc_ctor_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_global: Local<'_, v8::Object>,
    base_ctor: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let shadow: Local<v8::Object> = mk_ctor(scope, cb_shadow_noop, "", 0, undef).into();
    let child_proto_opt = get_prop(scope, base_ctor, "prototype")
        .and_then(as_obj)
        .map(|hp| super::iframe_proto::win_child_proto(scope, host_global, win, hp));
    if let Some(cp) = child_proto_opt {
        let pk = v8_str(scope, "prototype");
        v8::tc_scope!(let tc, scope);
        let _ = shadow.define_own_property(
            tc,
            pk.into(),
            cp.into(),
            PropertyAttribute::READ_ONLY
                | PropertyAttribute::DONT_ENUM
                | PropertyAttribute::DONT_DELETE,
        );
        let tr = v8::Boolean::new(tc, true);
        let ik = v8_str(tc, "_isChildRealmCtor");
        let _ = shadow.define_own_property(
            tc,
            ik.into(),
            tr.into(),
            PropertyAttribute::READ_ONLY
                | PropertyAttribute::DONT_ENUM
                | PropertyAttribute::DONT_DELETE,
        );
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    for prop in ["name", "length"] {
        if let Some(val) = get_prop(scope, base_ctor, prop) {
            let k = v8_str(scope, prop);
            v8::tc_scope!(let tc, scope);
            let _ = shadow.define_own_property(
                tc,
                k.into(),
                val,
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
            );
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
    }
    let _ = shadow.set_prototype(scope, base_ctor.into());

    let pack = v8::Array::new(scope, 4);
    let _ = pack.set_index(scope, 0, win.into());
    let _ = pack.set_index(scope, 2, base_ctor.into());
    if let Some(cp) = child_proto_opt {
        let _ = pack.set_index(scope, 3, cp.into());
    }
    let handler = v8::Object::new(scope);
    let cf = mk_fn(
        scope,
        cb_iframe_doc_ctor_construct,
        "construct",
        3,
        pack.into(),
    );
    set_prop(scope, handler, "construct", cf.into());
    let proxy = v8::Proxy::new(scope, shadow, handler)?;
    let _ = pack.set_index(scope, 1, proxy.into());
    if let Some(cp) = child_proto_opt {
        super::iframe_proto::set_child_proto_ctor_if_not_busy(scope, cp, proxy.into());
    }
    Some(proxy.into())
}
