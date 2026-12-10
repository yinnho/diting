//! Per-world WebIDL wrapper membrane for CDP isolated worlds (`Page.createIsolatedWorld`)
//! plus constructible `NavigateEvent`.
//!
//! Keeps main-world and isolated-world wrappers for `Navigation`,
//! `NavigationHistoryEntry`, `History`, `Document`, `Element`, `AbortSignal`,
//! `FormData`, `File`, and cross-world `Event` views strictly isolated from
//! author expandos and own-property method overrides while sharing live native
//! backing state. Zero cost when no isolated world is created (initialized
//! lazily on first read of `globalThis.__diting_iso_worlds`).

use v8::{
    self, FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute,
    PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::finalize_window::{make_native_fn, new_weak_map, wm_get, wm_set, RawCb};

pub(crate) fn world_membrane_external_refs() -> [RawCb; 8] {
    [
        cb_nav_ev_ctor,
        cb_nav_ev_prop_get,
        cb_nav_ev_noop,
        cb_iso_worlds_get,
        cb_iso_worlds_set,
        cb_wm_event_fields,
        cb_wm_event_set_target,
        cb_wm_entry_get_state,
    ]
}

fn priv_sym<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::Private> {
    let k = v8_str(scope, name);
    v8::Private::for_api(scope, Some(k))
}

fn get_or_create_nav_ev_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let sym = priv_sym(scope, "__diting_nav_ev_slots");
    if let Some(wm) = global
        .get_private(scope, sym)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(wm);
    }
    let wm = new_weak_map(scope, global)?;
    let _ = global.set_private(scope, sym, wm.into());
    Some(wm)
}

pub(crate) fn store_nav_ev_slot(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
    fields: Local<'_, v8::Object>,
) {
    if let Some(wm) = get_or_create_nav_ev_wm(scope, global) {
        wm_set(scope, wm, ev.into(), fields.into());
    }
}

const NAV_EV_PROPS: &[&str] = &[
    "navigationType",
    "destination",
    "canIntercept",
    "userInitiated",
    "hashChange",
    "signal",
    "formData",
    "downloadRequest",
    "info",
    "sourceElement",
    "hasUAVisualTransition",
];

unsafe extern "C" fn cb_nav_ev_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'NavigateEvent': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    if args.length() < 2 {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct 'NavigateEvent': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let type_v = args.get(0);
    let init_raw = args.get(1);
    let Ok(init) = Local::<v8::Object>::try_from(init_raw) else {
        throw_type_error(
            scope,
            "Failed to construct 'NavigateEvent': The provided value is not of type 'NavigateEventInit'.",
        );
        return;
    };
    let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(ev) = ev_ctor.new_instance(scope, &[type_v, init.into()]) else {
        return;
    };
    if let Some(proto) = get_prop(scope, global, "NavigateEvent")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        ev.set_prototype(scope, proto);
    }
    let fields = v8::Object::new(scope);
    let nav_type = get_prop(scope, init, "navigationType")
        .filter(|v| !v.is_undefined())
        .and_then(|v| v.to_string(scope))
        .unwrap_or_else(|| v8_str(scope, "push"));
    let dest = get_prop(scope, init, "destination")
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    let can_ic_b = get_prop(scope, init, "canIntercept").is_some_and(|v| v.boolean_value(scope));
    let can_ic = v8::Boolean::new(scope, can_ic_b);
    let user_init_b =
        get_prop(scope, init, "userInitiated").is_some_and(|v| v.boolean_value(scope));
    let user_init = v8::Boolean::new(scope, user_init_b);
    let hash_chg_b = get_prop(scope, init, "hashChange").is_some_and(|v| v.boolean_value(scope));
    let hash_chg = v8::Boolean::new(scope, hash_chg_b);
    let sig = get_prop(scope, init, "signal")
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    let fd = get_prop(scope, init, "formData")
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    let dl = get_prop(scope, init, "downloadRequest")
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    let info_v = get_prop(scope, init, "info").unwrap_or_else(|| v8::undefined(scope).into());
    let src_el = get_prop(scope, init, "sourceElement")
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    let ua_vis_b =
        get_prop(scope, init, "hasUAVisualTransition").is_some_and(|v| v.boolean_value(scope));
    let ua_vis = v8::Boolean::new(scope, ua_vis_b);
    set_prop(scope, fields, "navigationType", nav_type.into());
    set_prop(scope, fields, "destination", dest);
    set_prop(scope, fields, "canIntercept", can_ic.into());
    set_prop(scope, fields, "userInitiated", user_init.into());
    set_prop(scope, fields, "hashChange", hash_chg.into());
    set_prop(scope, fields, "signal", sig);
    set_prop(scope, fields, "formData", fd);
    set_prop(scope, fields, "downloadRequest", dl);
    set_prop(scope, fields, "info", info_v);
    set_prop(scope, fields, "sourceElement", src_el);
    set_prop(scope, fields, "hasUAVisualTransition", ua_vis.into());
    store_nav_ev_slot(scope, global, ev, fields);
    rv.set(ev.into());
}

unsafe extern "C" fn cb_nav_ev_prop_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let Some(&prop) = NAV_EV_PROPS.get(idx as usize) else {
        rv.set_undefined();
        return;
    };
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let sym = priv_sym(scope, "__diting_nav_ev_slots");
    if let Some(wm) = global
        .get_private(scope, sym)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(fields) =
            wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(val) = get_prop(scope, fields, prop) {
                rv.set(val);
                return;
            }
        }
    }
    throw_type_error(scope, "Illegal invocation");
}

unsafe extern "C" fn cb_nav_ev_noop(_info: *const FunctionCallbackInfo) {}

pub(crate) fn install_navigate_event_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let _ = get_or_create_nav_ev_wm(scope, global);
    let Some(old_ctor) = get_prop(scope, global, "NavigateEvent")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(proto) =
        get_prop(scope, old_ctor, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let tmpl = v8::FunctionTemplate::builder_raw(cb_nav_ev_ctor)
        .length(2)
        .build(scope);
    let nm = v8_str(scope, "NavigateEvent");
    tmpl.set_class_name(nm);
    let Some(ctor) = tmpl.get_function(scope) else {
        return;
    };
    ctor.set_name(nm);
    let ctor_obj: Local<v8::Object> = ctor.into();
    let pk: Local<Name> = v8_str(scope, "prototype").into();
    let _ = ctor_obj.define_own_property(
        scope,
        pk,
        proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    let ck: Local<Name> = v8_str(scope, "constructor").into();
    let _ = proto.define_own_property(scope, ck, ctor_obj.into(), PropertyAttribute::DONT_ENUM);
    if let Some(ev_ctor) = get_prop(scope, global, "Event") {
        let _ = ctor_obj.set_prototype(scope, ev_ctor);
    }
    for (idx, &prop) in NAV_EV_PROPS.iter().enumerate() {
        let d = v8::Integer::new(scope, idx as i32);
        let gn = format!("get {prop}");
        if let Some(gf) = make_native_fn(scope, cb_nav_ev_prop_get, &gn, 0, Some(d.into())) {
            let mut desc =
                PropertyDescriptor::new_from_get_set(gf.into(), v8::undefined(scope).into());
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let k: Local<Name> = v8_str(scope, prop).into();
            let _ = proto.define_property(scope, k, &desc);
        }
    }
    for m in ["intercept", "scroll"] {
        if let Some(f) = make_native_fn(scope, cb_nav_ev_noop, m, 0, None) {
            let k: Local<Name> = v8_str(scope, m).into();
            let _ = proto.define_own_property(scope, k, f.into(), PropertyAttribute::NONE);
        }
    }
    let _ = call_global(scope, global, "__diting_markNative", &[ctor_obj.into()]);
    let nk: Local<Name> = v8_str(scope, "NavigateEvent").into();
    let _ = global.define_own_property(scope, nk, ctor_obj.into(), PropertyAttribute::DONT_ENUM);
}

fn proto_chain_matches(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    ctor_name: &str,
) -> bool {
    let Some(target_proto) = get_prop(scope, global, ctor_name)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    else {
        return false;
    };
    let mut cur = obj.get_prototype(scope);
    for _ in 0..16 {
        let Some(pv) = cur else {
            return false;
        };
        if pv.strict_equals(target_proto) {
            return true;
        }
        let Ok(po) = Local::<v8::Object>::try_from(pv) else {
            return false;
        };
        if po.is_null() {
            return false;
        }
        cur = po.get_prototype(scope);
    }
    false
}

fn own_data_prop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let oc =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let k = v8_str(scope, name);
    let desc = call_method(
        scope,
        oc,
        "getOwnPropertyDescriptor",
        &[obj.into(), k.into()],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let vk = v8_str(scope, "value");
    if desc.has(scope, vk.into()) == Some(true) {
        desc.get(scope, vk.into())
    } else {
        None
    }
}

unsafe extern "C" fn cb_wm_event_fields(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ev) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    let out = v8::Object::new(scope);
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        if let Some(v) = st.get_index(scope, crate::native::event::S_TYPE) {
            set_prop(scope, out, "type", v);
        }
        if let Some(v) = st.get_index(scope, crate::native::event::S_BUBBLES) {
            set_prop(scope, out, "bubbles", v);
        }
        if let Some(v) = st.get_index(scope, crate::native::event::S_CANCELABLE) {
            set_prop(scope, out, "cancelable", v);
        }
        if let Some(v) = st.get_index(scope, crate::native::event::S_COMPOSED) {
            set_prop(scope, out, "composed", v);
        }
        if let Some(v) = st.get_index(scope, crate::native::event::S_PREVENTED) {
            set_prop(scope, out, "defaultPrevented", v);
        }
        if let Some(v) = st.get_index(scope, crate::native::event::S_PHASE) {
            set_prop(scope, out, "eventPhase", v);
        }
        if let Some(v) = st.get_index(scope, crate::native::event::S_TRUSTED) {
            set_prop(scope, out, "isTrusted", v);
        }
        if let Some(v) = st.get_index(scope, crate::native::event::S_STAMP) {
            set_prop(scope, out, "timeStamp", v);
        }
        if let Some(v) = st.get_index(scope, crate::native::event::S_DETAIL) {
            set_prop(scope, out, "detail", v);
        }
    }
    let kind = if proto_chain_matches(scope, global, ev, "NavigateEvent") {
        "NavigateEvent"
    } else if proto_chain_matches(scope, global, ev, "NavigationCurrentEntryChangeEvent") {
        "NavigationCurrentEntryChangeEvent"
    } else if proto_chain_matches(scope, global, ev, "CustomEvent") {
        "CustomEvent"
    } else if proto_chain_matches(scope, global, ev, "ToggleEvent") {
        "ToggleEvent"
    } else {
        "Event"
    };
    let kv = v8_str(scope, kind);
    set_prop(scope, out, "kind", kv.into());

    if kind == "ToggleEvent" {
        if let Some(evx_s) = get_prop(scope, global, "_evx")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|wm| wm_get(scope, wm, ev.into()))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            for k in ["oldState", "newState", "source"] {
                if let Some(v) = get_prop(scope, evx_s, k) {
                    set_prop(scope, out, k, v);
                }
            }
        }
    } else if kind == "NavigateEvent" {
        let sym = priv_sym(scope, "__diting_nav_ev_slots");
        let slot_fields = global
            .get_private(scope, sym)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|wm| wm_get(scope, wm, ev.into()))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let nf = v8::Object::new(scope);
        for &k in NAV_EV_PROPS {
            let val = slot_fields
                .and_then(|sf| get_prop(scope, sf, k))
                .or_else(|| own_data_prop(scope, global, ev, k))
                .unwrap_or_else(|| v8::null(scope).into());
            set_prop(scope, nf, k, val);
        }
        set_prop(scope, out, "navFields", nf.into());
    } else if kind == "NavigationCurrentEntryChangeEvent" {
        if let Some(v) = own_data_prop(scope, global, ev, "from") {
            set_prop(scope, out, "cecFrom", v);
        }
        if let Some(v) = own_data_prop(scope, global, ev, "navigationType") {
            set_prop(scope, out, "cecNavType", v);
        }
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_wm_event_set_target(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ev) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let Some(st) = crate::native::event::state_of(scope, ev) else {
        return;
    };
    st.set_index(scope, crate::native::event::S_TARGET, args.get(1));
    st.set_index(scope, crate::native::event::S_CURRENT, args.get(2));
    st.set_index(scope, crate::native::event::S_PATH, args.get(3));
}

unsafe extern "C" fn cb_wm_entry_get_state(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let val = super::nav_core_d1j::read_nav_entry_state(scope, global, args.get(0));
    rv.set(val);
}

const MEMBRANE_JS: &str = r#"(function(evFields, evSetTarget, entryGetState) {
  var realNav = globalThis.navigation;
  var realHist = globalThis.history;
  var realDoc = globalThis.document;
  var origETAdd = EventTarget.prototype.addEventListener;
  var origETRem = EventTarget.prototype.removeEventListener;
  var origETDisp = EventTarget.prototype.dispatchEvent;
  var origEvPrevent = Event.prototype.preventDefault;
  var origEvStop = Event.prototype.stopPropagation;
  var origEvStopImm = Event.prototype.stopImmediatePropagation;
  var origNavAdd = realNav.addEventListener;
  var origNavRem = realNav.removeEventListener;
  var origNavDisp = realNav.dispatchEvent;
  var origNavEntries = realNav.entries;
  var origNavCurDesc = Object.getOwnPropertyDescriptor(realNav, 'currentEntry')
    || Object.getOwnPropertyDescriptor(Navigation.prototype, 'currentEntry');
  var origNavUpd = realNav.updateCurrentEntry;
  var origNavNavigate = realNav.navigate;
  var origNavReload = realNav.reload;
  var origNavTraverse = realNav.traverseTo;
  var origNavBack = realNav.back;
  var origNavFwd = realNav.forward;

  var origFDGet = FormData.prototype.get;
  var origFDGetAll = FormData.prototype.getAll;
  var origFDSet = FormData.prototype.set;
  var origFDAppend = FormData.prototype.append;
  var origFDDelete = FormData.prototype.delete;
  var origFDHas = FormData.prototype.has;
  var origFDEntries = FormData.prototype.entries;
  var origFDKeys = FormData.prototype.keys;
  var origFDValues = FormData.prototype.values;
  var origFDForEach = FormData.prototype.forEach;

  var origFileName = Object.getOwnPropertyDescriptor(File.prototype, 'name');
  var origFileLM = Object.getOwnPropertyDescriptor(File.prototype, 'lastModified');
  var origFileWRP = Object.getOwnPropertyDescriptor(File.prototype, 'webkitRelativePath');
  var origBlobSize = Object.getOwnPropertyDescriptor(Blob.prototype, 'size');
  var origBlobType = Object.getOwnPropertyDescriptor(Blob.prototype, 'type');
  var origBlobText = Blob.prototype.text;
  var origBlobAB = Blob.prototype.arrayBuffer;
  var origBlobSlice = Blob.prototype.slice;

  var origSigAborted = Object.getOwnPropertyDescriptor(AbortSignal.prototype, 'aborted');
  var origSigReason = Object.getOwnPropertyDescriptor(AbortSignal.prototype, 'reason');
  var origSigThrow = AbortSignal.prototype.throwIfAborted;

  var unwrapMap = new WeakMap();
  var worlds = Object.create(null);
  var dispatchStack = [];

  function unwrap(v) {
    if (v && (typeof v === 'object' || typeof v === 'function')) {
      var info = unwrapMap.get(v);
      if (info) return info.real;
    }
    return v;
  }

  function getWorld(id) {
    var k = String(id);
    if (!worlds[k]) {
      worlds[k] = {
        id: id,
        wrappers: new WeakMap(),
        listenerWraps: new WeakMap(),
        nav: null,
        doc: null,
        hist: null,
        cachedHistEntry: null,
        cachedHistState: null,
        hasCachedHist: false
      };
    }
    return worlds[k];
  }

  function findProtoDesc(proto, prop) {
    var p = proto;
    for (var i = 0; i < 16 && p; i++) {
      var d = Object.getOwnPropertyDescriptor(p, prop);
      if (d) return d;
      p = Object.getPrototypeOf(p);
    }
    return null;
  }

  function wrapEntry(w, realEntry) {
    if (!realEntry || typeof realEntry !== 'object') return realEntry;
    realEntry = unwrap(realEntry);
    var cached = w.wrappers.get(realEntry);
    if (cached) return cached;
    var obj = Object.create(NavigationHistoryEntry.prototype);
    ['url', 'key', 'id', 'index', 'sameDocument'].forEach(function(prop) {
      var d = Object.getOwnPropertyDescriptor(realEntry, prop)
        || findProtoDesc(NavigationHistoryEntry.prototype, prop);
      Object.defineProperty(obj, prop, {
        configurable: true,
        enumerable: true,
        get: function() {
          return (d && d.get) ? d.get.call(realEntry) : realEntry[prop];
        }
      });
    });
    Object.defineProperty(obj, 'getState', {
      configurable: true,
      writable: true,
      value: function getState() {
        return entryGetState(realEntry);
      }
    });
    w.wrappers.set(realEntry, obj);
    unwrapMap.set(obj, { real: realEntry, world: w.id });
    return obj;
  }

  function wrapSignal(w, realSig) {
    if (!realSig || typeof realSig !== 'object') return realSig;
    realSig = unwrap(realSig);
    var cached = w.wrappers.get(realSig);
    if (cached) return cached;
    var obj = Object.create(AbortSignal.prototype);
    Object.defineProperty(obj, 'aborted', {
      configurable: true, enumerable: true,
      get: function() { return origSigAborted ? origSigAborted.get.call(realSig) : false; }
    });
    Object.defineProperty(obj, 'reason', {
      configurable: true, enumerable: true,
      get: function() { return origSigReason ? origSigReason.get.call(realSig) : undefined; }
    });
    Object.defineProperty(obj, 'throwIfAborted', {
      configurable: true, writable: true,
      value: function throwIfAborted() { return origSigThrow.call(realSig); }
    });
    Object.defineProperty(obj, 'addEventListener', {
      configurable: true, writable: true,
      value: function addEventListener(t, l, o) { return origETAdd.call(realSig, t, l, o); }
    });
    Object.defineProperty(obj, 'removeEventListener', {
      configurable: true, writable: true,
      value: function removeEventListener(t, l, o) { return origETRem.call(realSig, t, l, o); }
    });
    Object.defineProperty(obj, 'dispatchEvent', {
      configurable: true, writable: true,
      value: function dispatchEvent(e) { return origETDisp.call(realSig, unwrap(e)); }
    });
    w.wrappers.set(realSig, obj);
    unwrapMap.set(obj, { real: realSig, world: w.id });
    return obj;
  }

  function wrapFile(w, realFile) {
    if (!realFile || typeof realFile !== 'object') return realFile;
    realFile = unwrap(realFile);
    var cached = w.wrappers.get(realFile);
    if (cached) return cached;
    var isFile = (realFile instanceof File);
    var obj = Object.create(isFile ? File.prototype : Blob.prototype);
    if (isFile) {
      Object.defineProperty(obj, 'name', {
        configurable: true, enumerable: true,
        get: function() { return origFileName ? origFileName.get.call(realFile) : ''; }
      });
      Object.defineProperty(obj, 'lastModified', {
        configurable: true, enumerable: true,
        get: function() { return origFileLM ? origFileLM.get.call(realFile) : 0; }
      });
      if (origFileWRP) {
        Object.defineProperty(obj, 'webkitRelativePath', {
          configurable: true, enumerable: true,
          get: function() { return origFileWRP.get.call(realFile); }
        });
      }
    }
    Object.defineProperty(obj, 'size', {
      configurable: true, enumerable: true,
      get: function() { return origBlobSize ? origBlobSize.get.call(realFile) : 0; }
    });
    Object.defineProperty(obj, 'type', {
      configurable: true, enumerable: true,
      get: function() { return origBlobType ? origBlobType.get.call(realFile) : ''; }
    });
    Object.defineProperty(obj, 'text', {
      configurable: true, writable: true,
      value: function text() { return origBlobText.call(realFile); }
    });
    Object.defineProperty(obj, 'arrayBuffer', {
      configurable: true, writable: true,
      value: function arrayBuffer() { return origBlobAB.call(realFile); }
    });
    Object.defineProperty(obj, 'slice', {
      configurable: true, writable: true,
      value: function slice() { return wrapFile(w, origBlobSlice.apply(realFile, arguments)); }
    });
    w.wrappers.set(realFile, obj);
    unwrapMap.set(obj, { real: realFile, world: w.id });
    return obj;
  }

  function wrapFDVal(w, v) {
    if (v && typeof v === 'object' && (v instanceof Blob || v instanceof File)) {
      return wrapFile(w, v);
    }
    return v;
  }

  function wrapFormData(w, realFD) {
    if (!realFD || typeof realFD !== 'object') return realFD;
    realFD = unwrap(realFD);
    var cached = w.wrappers.get(realFD);
    if (cached) return cached;
    var obj = Object.create(FormData.prototype);
    Object.defineProperty(obj, 'get', {
      configurable: true, writable: true,
      value: function get(k) { return wrapFDVal(w, origFDGet.call(realFD, k)); }
    });
    Object.defineProperty(obj, 'getAll', {
      configurable: true, writable: true,
      value: function getAll(k) {
        return origFDGetAll.call(realFD, k).map(function(v) { return wrapFDVal(w, v); });
      }
    });
    Object.defineProperty(obj, 'set', {
      configurable: true, writable: true,
      value: function set(k, v) {
        var args = [k, unwrap(v)];
        if (arguments.length >= 3) args.push(arguments[2]);
        return origFDSet.apply(realFD, args);
      }
    });
    Object.defineProperty(obj, 'append', {
      configurable: true, writable: true,
      value: function append(k, v) {
        var args = [k, unwrap(v)];
        if (arguments.length >= 3) args.push(arguments[2]);
        return origFDAppend.apply(realFD, args);
      }
    });
    Object.defineProperty(obj, 'delete', {
      configurable: true, writable: true,
      value: function del(k) { return origFDDelete.call(realFD, k); }
    });
    Object.defineProperty(obj, 'has', {
      configurable: true, writable: true,
      value: function has(k) { return origFDHas.call(realFD, k); }
    });
    Object.defineProperty(obj, 'keys', {
      configurable: true, writable: true,
      value: function keys() { return origFDKeys.call(realFD); }
    });
    Object.defineProperty(obj, 'values', {
      configurable: true, writable: true,
      value: function* values() {
        var it = origFDValues.call(realFD);
        for (var v of it) yield wrapFDVal(w, v);
      }
    });
    Object.defineProperty(obj, 'entries', {
      configurable: true, writable: true,
      value: function* entries() {
        var it = origFDEntries.call(realFD);
        for (var pair of it) yield [pair[0], wrapFDVal(w, pair[1])];
      }
    });
    Object.defineProperty(obj, 'forEach', {
      configurable: true, writable: true,
      value: function forEach(cb, thisArg) {
        origFDForEach.call(realFD, function(v, k) {
          cb.call(thisArg, wrapFDVal(w, v), k, obj);
        });
      }
    });
    Object.defineProperty(obj, Symbol.iterator, {
      configurable: true, writable: true,
      value: obj.entries
    });
    w.wrappers.set(realFD, obj);
    unwrapMap.set(obj, { real: realFD, world: w.id });
    return obj;
  }

  function wrapElement(w, realEl) {
    if (!realEl || typeof realEl !== 'object') return realEl;
    realEl = unwrap(realEl);
    var cached = w.wrappers.get(realEl);
    if (cached) return cached;
    var proto = Object.getPrototypeOf(realEl);
    var target = Object.create(proto);
    var fnWraps = new WeakMap();
    var proxy = new Proxy(target, {
      get: function(t, p, recv) {
        if (Object.prototype.hasOwnProperty.call(t, p)) return t[p];
        var d = findProtoDesc(proto, p);
        if (!d) return undefined;
        if (d.get) {
          var v = d.get.call(realEl);
          if (v && typeof v === 'object' && v instanceof Element) return wrapElement(w, v);
          return v;
        }
        if (typeof d.value === 'function') {
          return function() {
            var args = Array.prototype.map.call(arguments, unwrap);
            if (p === 'addEventListener' && typeof args[1] === 'function') {
              var userFn = args[1];
              var wrapped = fnWraps.get(userFn);
              if (!wrapped) {
                wrapped = function(e) { return userFn.call(proxy, e); };
                Object.defineProperty(wrapped, '__diting_orig_listener', { value: userFn });
                fnWraps.set(userFn, wrapped);
              }
              args[1] = wrapped;
            } else if (p === 'removeEventListener' && typeof args[1] === 'function') {
              args[1] = fnWraps.get(args[1]) || args[1];
            }
            var r = d.value.apply(realEl, args);
            if (r && typeof r === 'object' && r instanceof Element) return wrapElement(w, r);
            return r;
          };
        }
        return d.value;
      },
      set: function(t, p, v) {
        var d = findProtoDesc(proto, p);
        if (d && d.set) {
          d.set.call(realEl, unwrap(v));
          return true;
        }
        t[p] = v;
        return true;
      },
      getPrototypeOf: function() { return proto; }
    });
    w.wrappers.set(realEl, proxy);
    unwrapMap.set(proxy, { real: realEl, world: w.id });
    return proxy;
  }

  function wrapEventForWorld(w, realEv, worldNav) {
    var f = evFields(realEv);
    if (!f) return realEv;
    var proto = Event.prototype;
    if (f.kind === 'NavigateEvent') proto = NavigateEvent.prototype;
    else if (f.kind === 'NavigationCurrentEntryChangeEvent') proto = NavigationCurrentEntryChangeEvent.prototype;
    else if (f.kind === 'CustomEvent') proto = CustomEvent.prototype;
    else if (f.kind === 'ToggleEvent') proto = ToggleEvent.prototype;

    var view = Object.create(proto);
    Object.defineProperties(view, {
      type: { configurable: true, enumerable: true, get: function() { return f.type; } },
      bubbles: { configurable: true, enumerable: true, get: function() { return !!f.bubbles; } },
      cancelable: { configurable: true, enumerable: true, get: function() { return !!f.cancelable; } },
      composed: { configurable: true, enumerable: true, get: function() { return !!f.composed; } },
      isTrusted: { configurable: true, enumerable: true, get: function() { return !!f.isTrusted; } },
      timeStamp: { configurable: true, enumerable: true, get: function() { return f.timeStamp; } },
      eventPhase: { configurable: true, enumerable: true, get: function() { return evFields(realEv).eventPhase; } },
      defaultPrevented: { configurable: true, enumerable: true, get: function() { return !!evFields(realEv).defaultPrevented; } },
      target: { configurable: true, enumerable: true, get: function() { return worldNav; } },
      currentTarget: { configurable: true, enumerable: true, get: function() { return worldNav; } },
      srcElement: { configurable: true, enumerable: true, get: function() { return worldNav; } },
      composedPath: { configurable: true, writable: true, value: function composedPath() { return [worldNav]; } },
      preventDefault: { configurable: true, writable: true, value: function preventDefault() { origEvPrevent.call(realEv); } },
      stopPropagation: { configurable: true, writable: true, value: function stopPropagation() { origEvStop.call(realEv); } },
      stopImmediatePropagation: { configurable: true, writable: true, value: function stopImmediatePropagation() { origEvStopImm.call(realEv); } }
    });
    if (f.kind === 'CustomEvent') {
      Object.defineProperty(view, 'detail', {
        configurable: true, enumerable: true,
        get: function() { return f.detail; }
      });
    } else if (f.kind === 'ToggleEvent') {
      Object.defineProperty(view, 'oldState', {
        configurable: true, enumerable: true,
        get: function() { return f.oldState; }
      });
      Object.defineProperty(view, 'newState', {
        configurable: true, enumerable: true,
        get: function() { return f.newState; }
      });
      Object.defineProperty(view, 'source', {
        configurable: true, enumerable: true,
        get: function() {
          var s = f.source;
          return (s && s instanceof Element) ? wrapElement(w, s) : (s || null);
        }
      });
    } else if (f.kind === 'NavigationCurrentEntryChangeEvent') {
      Object.defineProperty(view, 'from', {
        configurable: true, enumerable: true,
        get: function() { return f.cecFrom ? wrapEntry(w, f.cecFrom) : null; }
      });
      Object.defineProperty(view, 'navigationType', {
        configurable: true, enumerable: true,
        get: function() { return f.cecNavType; }
      });
    } else if (f.kind === 'NavigateEvent') {
      var nf = f.navFields || {};
      var wrappedSig = nf.signal ? wrapSignal(w, nf.signal) : null;
      var wrappedFD = nf.formData ? wrapFormData(w, nf.formData) : null;
      var wrappedSrc = (nf.sourceElement && nf.sourceElement instanceof Element)
        ? wrapElement(w, nf.sourceElement)
        : (nf.sourceElement || null);
      Object.defineProperties(view, {
        navigationType: { configurable: true, enumerable: true, get: function() { return nf.navigationType; } },
        destination: { configurable: true, enumerable: true, get: function() { return nf.destination; } },
        canIntercept: { configurable: true, enumerable: true, get: function() { return !!nf.canIntercept; } },
        userInitiated: { configurable: true, enumerable: true, get: function() { return !!nf.userInitiated; } },
        hashChange: { configurable: true, enumerable: true, get: function() { return !!nf.hashChange; } },
        signal: { configurable: true, enumerable: true, get: function() { return wrappedSig; } },
        formData: { configurable: true, enumerable: true, get: function() { return wrappedFD; } },
        downloadRequest: { configurable: true, enumerable: true, get: function() { return nf.downloadRequest; } },
        info: { configurable: true, enumerable: true, get: function() { return nf.info; } },
        hasUAVisualTransition: { configurable: true, enumerable: true, get: function() { return !!nf.hasUAVisualTransition; } },
        sourceElement: { configurable: true, enumerable: true, get: function() { return wrappedSrc; } },
        intercept: { configurable: true, writable: true, value: function intercept(o) {
          if (typeof realEv.intercept === 'function') return realEv.intercept(o);
        } },
        scroll: { configurable: true, writable: true, value: function scroll() {
          if (typeof realEv.scroll === 'function') return realEv.scroll();
        } }
      });
    }
    return view;
  }

  function makeWrappedListener(w, worldNav, listener) {
    if (typeof listener !== 'function' && !(listener && typeof listener === 'object' && typeof listener.handleEvent === 'function')) {
      return listener;
    }
    var byTarget = w.listenerWraps.get(listener);
    if (byTarget) return byTarget;
    var disp = function(ev) {
      var top = dispatchStack.length ? dispatchStack[dispatchStack.length - 1] : null;
      var sameWorld = top && top.realEv === ev && top.sourceWorld === w.id;
      var argEv;
      if (sameWorld) {
        evSetTarget(ev, worldNav, worldNav, [worldNav]);
        argEv = ev;
      } else {
        argEv = (w.id === 0 && (!top || top.sourceWorld === 0))
          ? ev
          : wrapEventForWorld(w, ev, worldNav);
      }
      try {
        if (typeof listener === 'function') {
          return listener.call(worldNav, argEv);
        }
        return listener.handleEvent(argEv);
      } finally {
        if (sameWorld) {
          evSetTarget(ev, realNav, realNav, [realNav]);
        }
      }
    };
    Object.defineProperty(disp, '__diting_orig_listener', { value: listener });
    w.listenerWraps.set(listener, disp);
    return disp;
  }

  // Patch main world (world 0) realNav so cross-world dispatch from isolated -> main works!
  var mainW = getWorld(0);
  mainW.nav = realNav;
  Object.defineProperty(realNav, 'addEventListener', {
    configurable: true, writable: true,
    value: function addEventListener(type, listener, options) {
      var wrapped = makeWrappedListener(mainW, realNav, listener);
      return origNavAdd.call(realNav, type, wrapped, options);
    }
  });
  Object.defineProperty(realNav, 'removeEventListener', {
    configurable: true, writable: true,
    value: function removeEventListener(type, listener, options) {
      var wrapped = mainW.listenerWraps.get(listener) || listener;
      return origNavRem.call(realNav, type, wrapped, options);
    }
  });
  Object.defineProperty(realNav, 'dispatchEvent', {
    configurable: true, writable: true,
    value: function dispatchEvent(ev) {
      dispatchStack.push({ sourceWorld: 0, realEv: ev });
      try {
        return origNavDisp.call(realNav, ev);
      } finally {
        dispatchStack.pop();
      }
    }
  });

  function createWorldNav(w) {
    if (w.nav) return w.nav;
    var nav = Object.create(Navigation.prototype);
    Object.defineProperties(nav, {
      currentEntry: {
        configurable: true, enumerable: true,
        get: function() {
          var cur = origNavCurDesc ? origNavCurDesc.get.call(realNav) : realNav.currentEntry;
          return cur ? wrapEntry(w, cur) : null;
        }
      },
      entries: {
        configurable: true, writable: true,
        value: function entries() {
          return origNavEntries.call(realNav).map(function(e) { return wrapEntry(w, e); });
        }
      },
      updateCurrentEntry: {
        configurable: true, writable: true,
        value: function updateCurrentEntry(o) { return origNavUpd.call(realNav, o); }
      },
      navigate: {
        configurable: true, writable: true,
        value: function navigate(u, o) { return origNavNavigate.call(realNav, u, o); }
      },
      reload: {
        configurable: true, writable: true,
        value: function reload(o) { return origNavReload.call(realNav, o); }
      },
      traverseTo: {
        configurable: true, writable: true,
        value: function traverseTo(k, o) { return origNavTraverse.call(realNav, k, o); }
      },
      back: {
        configurable: true, writable: true,
        value: function back(o) { return origNavBack.call(realNav, o); }
      },
      forward: {
        configurable: true, writable: true,
        value: function forward(o) { return origNavFwd.call(realNav, o); }
      },
      canGoBack: {
        configurable: true, enumerable: true,
        get: function() { return realNav.canGoBack; }
      },
      canGoForward: {
        configurable: true, enumerable: true,
        get: function() { return realNav.canGoForward; }
      },
      transition: {
        configurable: true, enumerable: true,
        get: function() { return realNav.transition; }
      },
      addEventListener: {
        configurable: true, writable: true,
        value: function addEventListener(type, listener, options) {
          var wrapped = makeWrappedListener(w, nav, listener);
          return origNavAdd.call(realNav, type, wrapped, options);
        }
      },
      removeEventListener: {
        configurable: true, writable: true,
        value: function removeEventListener(type, listener, options) {
          var wrapped = w.listenerWraps.get(listener) || listener;
          return origNavRem.call(realNav, type, wrapped, options);
        }
      },
      dispatchEvent: {
        configurable: true, writable: true,
        value: function dispatchEvent(ev) {
          dispatchStack.push({ sourceWorld: w.id, realEv: ev });
          try {
            return origNavDisp.call(realNav, ev);
          } finally {
            dispatchStack.pop();
          }
        }
      }
    });
    w.nav = nav;
    return nav;
  }

  function createWorldHistory(w) {
    if (w.hist) return w.hist;
    var target = Object.create(History.prototype);
    var hist = new Proxy(target, {
      get: function(t, p) {
        if (Object.prototype.hasOwnProperty.call(t, p)) return t[p];
        if (p === 'state') {
          var raw = realHist.state;
          if (!w.hasCachedHist || w.cachedHistEntry !== raw) {
            w.cachedHistEntry = raw;
            w.hasCachedHist = true;
            w.cachedHistState = (raw === null || raw === undefined) ? raw : structuredClone(raw);
          }
          return w.cachedHistState;
        }
        var v = realHist[p];
        if (typeof v === 'function') {
          return function() {
            var r = v.apply(realHist, arguments);
            w.hasCachedHist = false;
            return r;
          };
        }
        return v;
      },
      set: function(t, p, v) {
        if (p === 'scrollRestoration') { realHist.scrollRestoration = v; return true; }
        t[p] = v;
        return true;
      }
    });
    w.hist = hist;
    return hist;
  }

  function createWorldDocument(w) {
    if (w.doc) return w.doc;
    var target = Object.create(Object.getPrototypeOf(realDoc));
    var doc = new Proxy(target, {
      get: function(t, p) {
        if (Object.prototype.hasOwnProperty.call(t, p)) return t[p];
        var v = realDoc[p];
        if (typeof v === 'function') {
          return function() {
            var args = Array.prototype.map.call(arguments, unwrap);
            var r = v.apply(realDoc, args);
            if (r && typeof r === 'object' && r instanceof Element) return wrapElement(w, r);
            return r;
          };
        }
        if (v && typeof v === 'object' && v instanceof Element) return wrapElement(w, v);
        return v;
      },
      set: function(t, p, v) {
        realDoc[p] = unwrap(v);
        return true;
      }
    });
    w.doc = doc;
    return doc;
  }

  var backing = Object.create(null);
  return new Proxy(backing, {
    set: function(t, id, isoProxy) {
      t[id] = isoProxy;
      if (isoProxy && typeof isoProxy === 'object') {
        var w = getWorld(id);
        isoProxy.navigation = createWorldNav(w);
        isoProxy.history = createWorldHistory(w);
        isoProxy.document = createWorldDocument(w);
      }
      return true;
    }
  });
})"#;

unsafe extern "C" fn cb_iso_worlds_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let sym = priv_sym(scope, "__diting_iso_worlds_proxy");
    if let Some(existing) = global.get_private(scope, sym) {
        if !existing.is_undefined() {
            rv.set(existing);
            return;
        }
    }
    let Some(ev_fields_fn) = make_native_fn(scope, cb_wm_event_fields, "", 1, None) else {
        rv.set_undefined();
        return;
    };
    let Some(ev_set_target_fn) = make_native_fn(scope, cb_wm_event_set_target, "", 4, None) else {
        rv.set_undefined();
        return;
    };
    let Some(entry_gs_fn) = make_native_fn(scope, cb_wm_entry_get_state, "", 1, None) else {
        rv.set_undefined();
        return;
    };
    v8::tc_scope!(let tc, scope);
    let src = v8_str(tc, MEMBRANE_JS);
    let proxy = v8::Script::compile(tc, src, None)
        .and_then(|s| s.run(tc))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|factory| {
            let undef = v8::undefined(tc);
            factory.call(
                tc,
                undef.into(),
                &[
                    ev_fields_fn.into(),
                    ev_set_target_fn.into(),
                    entry_gs_fn.into(),
                ],
            )
        });
    if tc.has_caught() {
        tc.reset();
    }
    if let Some(p) = proxy {
        let _ = global.set_private(tc, sym, p);
        rv.set(p);
    } else {
        rv.set_undefined();
    }
}

unsafe extern "C" fn cb_iso_worlds_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let sym = priv_sym(scope, "__diting_iso_worlds_proxy");
    let _ = global.set_private(scope, sym, args.get(0));
}

pub(crate) fn install_world_membrane(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let (Some(gf), Some(sf)) = (
        make_native_fn(scope, cb_iso_worlds_get, "", 0, None),
        make_native_fn(scope, cb_iso_worlds_set, "", 1, None),
    ) {
        let mut desc = PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let k: Local<Name> = v8_str(scope, "__diting_iso_worlds").into();
        let _ = global.define_property(scope, k, &desc);
    }
}
