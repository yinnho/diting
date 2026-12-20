//! Split from `collections_api.rs`: `HTMLOptionsCollection` / `RadioNodeList` /
//! `HTMLFormControlsCollection` callbacks plus tamper-proof static `NodeList`
//! factory and prototype accessors (`length`, `item`).

use super::collections_api::{lookup_controls, slot_arr, store_slot, PRIV_COLL_RADIOS};
use crate::webidl::core::convert::{dom_string, illegal_invocation, unsigned_long};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{as_arr, as_obj, idx_obj, istr, priv_get, priv_set, webidl_cb};
use crate::webidl::core::value_families::{
    call_method, define_method_on, push_hide_list, require_args,
};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{
    define_accessor, make_native_fn, make_native_fn_fast, SyncCFunction, SyncCFunctionInfo,
};
use v8::{Local, Name, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_static_nl_make, cb_static_nl_len, cb_static_nl_item,
);

fn static_nl_len_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(
        scope,
        b"diting#static-nl-len",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    v8::Private::for_api(scope, Some(k))
}

fn static_nl_items_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(
        scope,
        b"diting#static-nl-items",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    v8::Private::for_api(scope, Some(k))
}

// ---------------------------------------------------------------------------
// Tamper-proof static NodeList factory & NodeList.prototype.{length, item}
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_static_nl_make(scope, global, args, mut rv) -> Option<()> {
    let nl = super::dom_shims_events::alloc_nodelist_obj(scope, global)?;

    let mut len = 0u32;
    let items_copy = v8::Array::new(scope, 0);
    if let Some(els) = as_obj(args.get(0)) {
        let lk = istr(scope, b"length");
        len = els
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(v) = els.get_index(scope, i) {
                items_copy.set_index(scope, i, v);
                let ik: Local<Name> = v8::String::new(scope, &i.to_string()).unwrap().into();
                let _ = nl.define_own_property(scope, ik, v, PropertyAttribute::READ_ONLY);
            }
        }
    }
    let len_pk = static_nl_len_key(scope);
    let items_pk = static_nl_items_key(scope);
    let lenv = v8::Integer::new_from_unsigned(scope, len);
    let _ = nl.set_private(scope, len_pk, lenv.into());
    let _ = nl.set_private(scope, items_pk, items_copy.into());
    rv.set(nl.into());
});

fn radio_list_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _data: Local<'_, v8::Value>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let ctx = super::collections_api::get_coll_ctx(scope)?;
    let st = store_slot(scope, ctx, this.into())?;
    let kk = istr(scope, b"kind");
    if st
        .get(scope, kk.into())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "radio")
    {
        slot_arr(scope, st)
    } else {
        None
    }
}

#[inline(never)]
fn fast_nl_len_get_slow(
    recv: Local<v8::Object>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> u32 {
    // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
    v8::callback_scope!(unsafe scope, opts);
    if let Some(len) = super::live_collections::live_nodelist_len(scope, recv) {
        return len;
    }
    let len_pk = static_nl_len_key(scope);
    if let Some(v) = recv.get_private(scope, len_pk) {
        if let Some(len) = v.uint32_value(scope) {
            return len;
        }
    }
    if let Some(arr) = radio_list_arr(scope, opts.data, recv) {
        return arr.length();
    }
    illegal_invocation(scope);
    0
}

// SAFETY: V8 TurboFan invokes Fast API callbacks with valid handles and a
// non-null `FastApiCallbackOptions` pointer for the duration of the call.
unsafe extern "C" fn fast_nl_len_get(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> u32 {
    // SAFETY: `options` is guaranteed non-null and valid for this Fast API call.
    let opts = unsafe { &*options };
    if let Some(owner_nid) = super::live_collections::native_child_nodes_owner_nid_fast(recv) {
        // SAFETY: `opts` belongs to the currently entered isolate on this thread.
        let addr = unsafe { diting_runtime::isolate_identity(opts.isolate_unchecked()) };
        if let Some(cnt) =
            crate::dom_direct::with_dom_tree_by_addr(addr, |h| h.child_count(owner_nid))
        {
            return cnt.max(0) as u32;
        }
    }
    fast_nl_len_get_slow(recv, opts)
}

static FAST_NL_LEN_GET_INFO: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Uint32.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_NL_LEN_GET: SyncCFunction = SyncCFunction::new(
    fast_nl_len_get as *const std::ffi::c_void,
    &FAST_NL_LEN_GET_INFO,
);

webidl_cb!(fn cb_static_nl_len(scope, args, mut rv) {
    let this = args.this();
    if let Some(len) = super::live_collections::live_nodelist_len(scope, this) {
        rv.set_uint32(len);
        return;
    }
    let len_pk = static_nl_len_key(scope);
    if let Some(v) = this.get_private(scope, len_pk) {
        if v.is_uint32() {
            rv.set(v);
            return;
        }
    }
    if let Some(arr) = radio_list_arr(scope, args.data(), this) {
        rv.set_uint32(arr.length());
        return;
    }
    illegal_invocation(scope);
});

webidl_cb!(fn cb_static_nl_item(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let is_live = super::live_collections::live_nodelist_len(scope, this).is_some();
    let items_pk = static_nl_items_key(scope);
    let items_opt = this.get_private(scope, items_pk).and_then(as_arr);
    let radio_opt = if !is_live && items_opt.is_none() {
        radio_list_arr(scope, args.data(), this)
    } else {
        None
    };
    if !is_live && items_opt.is_none() && radio_opt.is_none() {
        illegal_invocation(scope);
        return None;
    }
    const PRE: &str = "Failed to execute 'item' on 'NodeList'";
    if !require_args(scope, args.length(), 1, PRE) {
        return None;
    }
    let idx_f = unsigned_long(scope, args.get(0), PRE)?;
    let idx = idx_f as u32;
    if let Some(items) = items_opt.or(radio_opt) {
        if idx < items.length() {
            if let Some(v) = items.get_index(scope, idx) {
                if !v.is_null_or_undefined() {
                    rv.set(v);
                    return None;
                }
            }
        }
        rv.set_null();
        return None;
    }
    if let Some(v) = this.get_index(scope, idx) {
        if !v.is_null_or_undefined() {
            rv.set(v);
            return None;
        }
    }
    rv.set_null();
});

pub(crate) fn install_static_nodelist_hardening<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let nk = istr(scope, b"NodeList");
    let pk = istr(scope, b"prototype");
    if let Some(nlp) = global
        .get(scope, nk.into())
        .and_then(as_obj)
        .and_then(|c| c.get(scope, pk.into()))
        .and_then(as_obj)
    {
        if let Some(gf) = make_native_fn_fast(
            scope,
            cb_static_nl_len,
            FAST_NL_LEN_GET.as_slice(),
            "get length",
            0,
            None,
        ) {
            let lk: Local<Name> = istr(scope, b"length").into();
            define_accessor(scope, &h, nlp, lk, Some(gf), None, true, true);
        }
        define_method_on(scope, nlp, "item", 1, cb_static_nl_item, None);
    }
    if let Some(mk) = make_native_fn(scope, cb_static_nl_make, "_nodeList", 1, None) {
        let k: Local<Name> = istr(scope, b"_nodeList").into();
        let _ = global.define_own_property(scope, k, mk.into(), PropertyAttribute::DONT_ENUM);
        push_hide_list(scope, global, "_nodeList");
        priv_set(scope, global, b"diting#g:mkNodeList", mk.into());
    }
}

// ---------------------------------------------------------------------------
// HTMLOptionsCollection, RadioNodeList & HTMLFormControlsCollection callbacks
// ---------------------------------------------------------------------------

webidl_cb!(pub(crate) fn cb_opt_len_set(scope, args) -> Option<()> {
    let Some(ctx) = super::collections_api::get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return None;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return None;
    };
    let n_f = unsigned_long(
        scope,
        args.get(0),
        "Failed to set the 'length' property on 'HTMLOptionsCollection'",
    )?;
    let n = n_f as u32;
    if n > 100_000 {
        return None;
    }
    let arr = slot_arr(scope, st)?;
    let cur = arr.length();
    let ok = istr(scope, b"owner");
    let sel_opt = st.get(scope, ok.into()).and_then(as_obj);
    if n < cur {
        let pnk = istr(scope, b"parentNode");
        for i in (n..cur).rev() {
            if let Some(o) = idx_obj(scope, arr, i) {
                if let Some(p) = o.get(scope, pnk.into()).and_then(as_obj) {
                    let _ = call_method(scope, p, "removeChild", &[o.into()]);
                }
            }
        }
        let lk = istr(scope, b"length");
        let _ = arr.set(
            scope,
            lk.into(),
            v8::Integer::new_from_unsigned(scope, n).into(),
        );
        if let Some(sel) = sel_opt {
            let global = scope.get_current_context().global(scope);
            crate::webidl::html::html_controls_sel::select_ask_for_reset(scope, global, sel);
        }
    } else if n > cur {
        let sel = sel_opt?;
        let odk = istr(scope, b"ownerDocument");
        let doc = sel.get(scope, odk.into()).and_then(as_obj)?;
        let opt_tag: Local<v8::Value> = istr(scope, b"option").into();
        for i in cur..n {
            if let Some(o) = call_method(scope, doc, "createElement", &[opt_tag]) {
                let _ = call_method(scope, sel, "appendChild", &[o]);
                arr.set_index(scope, i, o);
            }
        }
        let global = scope.get_current_context().global(scope);
        crate::webidl::html::html_controls_sel::select_ask_for_reset(scope, global, sel);
    }
});

webidl_cb!(pub(crate) fn cb_opt_sel_get(scope, args, mut rv) {
    let Some(ctx) = super::collections_api::get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    let ok = istr(scope, b"owner");
    let sik = istr(scope, b"selectedIndex");
    rv_opt(&mut rv, st
        .get(scope, ok.into())
        .and_then(as_obj)
        .and_then(|sel| sel.get(scope, sik.into())));
});

webidl_cb!(pub(crate) fn cb_opt_sel_set(scope, args) {
    let Some(ctx) = super::collections_api::get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    let ok = istr(scope, b"owner");
    let sik = istr(scope, b"selectedIndex");
    if let Some(sel) = st.get(scope, ok.into()).and_then(as_obj) {
        let _ = sel.set(scope, sik.into(), args.get(0));
    }
});

webidl_cb!(pub(crate) fn cb_opt_add(scope, args) {
    let Some(ctx) = super::collections_api::get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'add' on 'HTMLOptionsCollection'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let ok = istr(scope, b"owner");
    if let Some(sel) = st.get(scope, ok.into()).and_then(as_obj) {
        let before: Local<v8::Value> = if args.length() < 2 || args.get(1).is_undefined() {
            v8::null(scope).into()
        } else {
            args.get(1)
        };
        let _ = call_method(scope, sel, "add", &[args.get(0), before]);
    }
});

webidl_cb!(pub(crate) fn cb_opt_remove(scope, args) {
    let Some(ctx) = super::collections_api::get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'remove' on 'HTMLOptionsCollection'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(n) = args.get(0).int32_value(scope) else {
        return;
    };
    if n < 0 {
        return;
    }
    if let Some(arr) = slot_arr(scope, st) {
        if let Some(o) = idx_obj(scope, arr, n as u32) {
            let pnk = istr(scope, b"parentNode");
            if let Some(p) = o.get(scope, pnk.into()).and_then(as_obj) {
                let _ = call_method(scope, p, "removeChild", &[o.into()]);
            }
        }
    }
});

fn is_radio_input(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> bool {
    let lk = istr(scope, b"localName");
    let tk = istr(scope, b"type");
    el.get(scope, lk.into())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "input")
        && el
            .get(scope, tk.into())
            .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("radio"))
}

webidl_cb!(pub(crate) fn cb_radio_val_get(scope, args, mut rv) {
    let Some(items) = priv_get(scope, args.this(), PRIV_COLL_RADIOS).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let ck = istr(scope, b"checked");
    let vk = istr(scope, b"value");
    for i in 0..items.length() {
        if let Some(el) = idx_obj(scope, items, i) {
            if is_radio_input(scope, el)
                && el
                    .get(scope, ck.into())
                    .is_some_and(|v| v.boolean_value(scope))
            {
                if let Some(v) = el.get(scope, vk.into()) {
                    rv.set(v);
                    return;
                }
            }
        }
    }
    rv.set(v8::String::empty(scope).into());
});

webidl_cb!(pub(crate) fn cb_radio_val_set(scope, args) {
    let Some(items) = priv_get(scope, args.this(), PRIV_COLL_RADIOS).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let Some(want) = dom_string(
        scope,
        args.get(0),
        "Failed to set the 'value' property on 'RadioNodeList'",
    ) else {
        return;
    };
    let vk = istr(scope, b"value");
    let ck = istr(scope, b"checked");
    for i in 0..items.length() {
        if let Some(el) = idx_obj(scope, items, i) {
            if is_radio_input(scope, el)
                && el
                    .get(scope, vk.into())
                    .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == want)
            {
                let _ = el.set(scope, ck.into(), v8::Boolean::new(scope, true).into());
                return;
            }
        }
    }
});

webidl_cb!(pub(crate) fn cb_ctrl_named_item(scope, args, mut rv) {
    let Some(ctx) = super::collections_api::get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'namedItem' on 'HTMLFormControlsCollection'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(name) = dom_string(scope, args.get(0), PRE) else {
        return;
    };
    let ok = istr(scope, b"owner");
    let owner = st.get(scope, ok.into());
    let hit = slot_arr(scope, st).and_then(|a| lookup_controls(scope, ctx, owner, a, &name));
    rv.set(hit.unwrap_or_else(|| v8::null(scope).into()));
});
